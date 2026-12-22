//! Phase 1 pure Lisp-2 contracts (ADR-087).

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn bootstrap_eval(src: &str) -> Result<Value, String> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    bootstrap::eval_source(&ctx, "lisp2-pure.zio", src).map_err(|error| format!("{error}"))
}

fn vm_eval(src: &str) -> Result<Value, String> {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let result = session.eval("lisp2-pure.zio", src);
    match result.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(result.value.expect("VM evaluation must produce a value")),
    }
}

fn assert_both(src: &str, expected: &str) {
    for (face, result) in [("bootstrap", bootstrap_eval(src)), ("vm", vm_eval(src))] {
        let value = result.unwrap_or_else(|error| panic!("{face}: {error}"));
        assert_eq!(format!("{value:?}"), expected, "{face}");
    }
}

#[test]
fn lexical_values_do_not_shadow_function_heads() {
    assert_both(
        "(let ((list 42)) (list 1 2))",
        "List([Integer(1), Integer(2)], None)",
    );
}

#[test]
fn higher_order_arguments_require_function_values() {
    assert_both("(map #'inc [1 2])", "Vector([Integer(2), Integer(3)])");
    for (face, result) in [
        ("bootstrap", bootstrap_eval("(map + [1 2])")),
        ("vm", vm_eval("(map + [1 2])")),
    ] {
        let error = result.expect_err(face);
        assert!(
            error.contains("function"),
            "{face}: expected function-slot read error, got {error}"
        );
    }
}

#[test]
fn defn_and_defgeneric_install_function_slot_bindings() {
    assert_both(
        "(defun inc-one (x) (+ x 1)) (call #'inc-one 4)",
        "Integer(5)",
    );
    assert_both(
        "(defgeneric identity-g (x)) (defmethod identity-g ((x Integer)) x) (identity-g 7)",
        "Integer(7)",
    );
}

#[test]
fn thread_call_step_invokes_a_function_value() {
    assert_both("(let ((f #'+)) (-> 3 (call f 4)))", "Integer(7)");
}

#[test]
fn duplicate_core_implementations_are_removed() {
    assert_both(
        "[(filter #'odd? [1 2 3]) (str-join \",\" [\"a\" \"b\"]) ]",
        "Vector([Vector([Integer(1), Integer(3)]), String(\"a,b\")])",
    );
}

#[test]
fn flet_and_labels_shadow_parameter_values_without_leaking_ownership() {
    assert_both(
        "(defun outer-f (list) (flet ((list (x) (+ x 1))) (list 4))) (outer-f 99)",
        "Integer(5)",
    );
    assert_both(
        "(labels ((even-local (n) (if (= n 0) true (odd-local (- n 1)))) (odd-local (n) (if (= n 0) false (even-local (- n 1))))) (even-local 8))",
        "Boolean(true)",
    );
}

/// Run one module unit, then a second unit that requires it, on ONE
/// context per face: a header opens its own source unit (ADR-098), and a
/// fully qualified name resolves only after a require (决定 5).
fn two_units(module: &str, check: &str) -> [(&'static str, Result<Value, String>); 2] {
    let ast = {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
        bootstrap::eval_source(&ctx, "module.zio", module)
            .map_err(|error| format!("{error}"))
            .and_then(|_| {
                bootstrap::eval_source(&ctx, "use.zio", check).map_err(|error| format!("{error}"))
            })
    };
    let vm = {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
        bytecode::run_source(&ctx, "module.zio", module)
            .map_err(|error| format!("{error}"))
            .and_then(|_| {
                bytecode::run_source(&ctx, "use.zio", check).map_err(|error| format!("{error}"))
            })
    };
    [("bootstrap", ast), ("vm", vm)]
}

#[test]
fn qualified_module_names_preserve_function_and_value_slots() {
    // A `defun` export occupies the FUNCTION slot only; a `def` export
    // holds the VALUE slot. The qualified path keeps that split, and a
    // value-only export is invoked through `call`.
    let function_export = "(module module/function (export [f]))\n(defun f () 42)\n";
    for (face, result) in two_units(
        function_export,
        "(require [module/function])\n(module/function/f)",
    ) {
        let value = result.unwrap_or_else(|error| panic!("{face}: {error}"));
        assert_eq!(format!("{value:?}"), "Integer(42)", "{face}");
    }
    for (face, result) in two_units(
        function_export,
        "(require [module/function])\nmodule/function/f",
    ) {
        let error = result.expect_err(face);
        assert!(
            error.contains("not found") || error.contains("call"),
            "{face}: a function export must not enter the value slot: {error}"
        );
    }
    let value_export = "(module module/value (export [f]))\n(def f (fn () 42))\n";
    for (face, result) in two_units(
        value_export,
        "(require [module/value])\n(call module/value/f)",
    ) {
        let value = result.unwrap_or_else(|error| panic!("{face}: {error}"));
        assert_eq!(format!("{value:?}"), "Integer(42)", "{face}");
    }
    for (face, result) in two_units(value_export, "(require [module/value])\n(module/value/f)") {
        let error = result.expect_err(face);
        assert!(error.contains("call"), "{face}: {error}");
    }
}

#[test]
fn warmed_function_reference_observes_outer_redefinition() {
    assert_both(
        "(let () (defun changing (x) (+ x 1)) (defun call-changing (x) (changing x)) (call-changing 4) (defun changing (x) (+ x 2)) (call-changing 4))",
        "Integer(6)",
    );
}

#[test]
fn function_reference_to_a_pending_local_definition_is_typed() {
    for (face, result) in [
        (
            "bootstrap",
            bootstrap_eval("(let () (call #'later) (defun later () 42))"),
        ),
        ("vm", vm_eval("(let () (call #'later) (defun later () 42))")),
    ] {
        let error = result.expect_err(face);
        assert!(error.contains("uninitialized"), "{face}: {error}");
    }
}

#[test]
fn local_functions_preserve_same_named_values_and_captures() {
    for source in [
        "(let ((x 40)) (flet ((x () 2)) (+ x (x))))",
        "(let ((x 39)) (flet ((x () 2)) (call (fn () (set! x 40))) (+ x (x))))",
        "(flet ((x () 1)) (flet ((x () (+ (x) 1))) (+ 40 (call (fn () (x))))))",
        "(let ((x 40)) (labels ((x () (y)) (y () (+ x 2))) (call #'x)))",
        "(let ((x 40)) (flet ((x () 2)) (call (fn () (+ x (call #'x))))))",
        "(flet ((x () 2)) (let ((x 40)) (call (fn () (+ x (x))))))",
        "(let ((x 40)) (flet ((x () 2)) (call (call (fn () (fn () (+ x (x))))))))",
    ] {
        assert_both(source, "Integer(42)");
    }
}

#[test]
fn flet_function_binding_cannot_be_mutated_as_a_value() {
    for (face, result) in [
        ("bootstrap", bootstrap_eval("(flet ((f (x) x)) (set! f 1))")),
        ("vm", vm_eval("(flet ((f (x) x)) (set! f 1))")),
    ] {
        assert!(
            result.is_err(),
            "{face}: set! must reject flet function names"
        );
    }
}

// ── ADR-087 D1 call-head grammar ─────────────────────────────────────

#[test]
fn fn_and_lambda_heads_stay_direct_calls() {
    assert_both("((fn (x) (* x x)) 5)", "Integer(25)");
    assert_both("((fn (x) (+ x 1)) 4)", "Integer(5)");
}

#[test]
fn keyword_head_is_a_get_call() {
    assert_both("(get {:a 42} :a)", "Integer(42)");
    // The map form evaluates exactly once — as get's first argument.
    assert_both(
        "(def kw-hits 0) [(get (do (set! kw-hits (+ kw-hits 1)) {:a 9}) :a) kw-hits]",
        "Vector([Integer(9), Integer(1)])",
    );
    // A missing key is get's typed refusal, not a nil read.
    for (face, result) in [
        ("bootstrap", bootstrap_eval("(get {:a 1} :missing)")),
        ("vm", vm_eval("(get {:a 1} :missing)")),
    ] {
        let error = result.expect_err(face);
        assert!(error.contains("key not found"), "{face}: {error}");
    }
}

#[test]
fn keyword_head_is_not_a_call_head() {
    // ADR-096 S6: a keyword is not a call head; `get` is the one reading
    // (a missing key is get's typed refusal above).
    for (face, source) in [("bootstrap", "(:a)"), ("vm", "(:a)")] {
        let result = if face == "bootstrap" {
            bootstrap_eval(source)
        } else {
            vm_eval(source)
        };
        let error = result.expect_err(&format!("{face}: {source}"));
        assert!(
            error.contains("a keyword is not a call head"),
            "{face}: {source} -> {error}"
        );
    }
    assert_both("(get {:a 1} :a)", "Integer(1)");
}

#[test]
fn compound_value_heads_are_typed_rejections_with_call_hint() {
    for (face, source) in [
        ("bootstrap", "(defun ten (x) x) ((identity #'ten) 3)"),
        ("bootstrap", "([1 2 3] 0)"),
        ("bootstrap", "(defun mk (k) (fn (x) (+ x k))) ((mk 10) 5)"),
        ("vm", "(defun ten (x) x) ((identity #'ten) 3)"),
        ("vm", "([1 2 3] 0)"),
        ("vm", "(defun mk (k) (fn (x) (+ x k))) ((mk 10) 5)"),
    ] {
        let result = if face == "bootstrap" {
            bootstrap_eval(source)
        } else {
            vm_eval(source)
        };
        let error = result.expect_err(&format!("{face}: {source}"));
        assert!(
            error.contains("call function values with (call f ...)"),
            "{face}: {source} must carry the call hint: {error}"
        );
    }
}

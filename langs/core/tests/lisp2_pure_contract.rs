//! Phase 1 pure Lisp-2 contracts (ADR-087).

use zio_core::bootstrap::{self, ModuleRoots};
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
        "(let [list 42] (list 1 2))",
        "List([Integer(1), Integer(2)], None)",
    );
}

#[test]
fn higher_order_arguments_require_function_values() {
    assert_both("(map #'inc [1 2])", "List([Integer(2), Integer(3)], None)");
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
        "(defn inc-one [x] (+ x 1)) (funcall #'inc-one 4)",
        "Integer(5)",
    );
    assert_both(
        "(defgeneric identity-g [x]) (defmethod identity-g ((x Integer)) x) (identity-g 7)",
        "Integer(7)",
    );
}

#[test]
fn thread_call_step_invokes_a_function_value() {
    assert_both("(let [f #'+] (-> 3 (call f 4)))", "Integer(7)");
}

#[test]
fn duplicate_core_implementations_are_removed() {
    assert_both(
        "[(filter #'odd? [1 2 3]) (str-join \",\" \"a\" \"b\") ]",
        "Vector([Vector([Integer(1), Integer(3)]), String(\"a,b\")])",
    );
}

#[test]
fn flet_and_labels_shadow_parameter_values_without_leaking_ownership() {
    assert_both(
        "(defun outer-f [list] (flet ((list [x] (+ x 1))) (list 4))) (outer-f 99)",
        "Integer(5)",
    );
    assert_both(
        "(labels ((even-local [n] (if (= n 0) true (odd-local (- n 1)))) (odd-local [n] (if (= n 0) false (even-local (- n 1))))) (even-local 8))",
        "Boolean(true)",
    );
}

#[test]
fn qualified_module_names_preserve_function_and_value_slots() {
    assert_both(
        "(module :module-function :export [f] (defn f [] 42)) (module-function/f)",
        "Integer(42)",
    );
    assert_both(
        "(module :module-function-value :export [f] (defn f [] 42)) (funcall #'module-function-value/f)",
        "Integer(42)",
    );
    for (face, result) in [
        (
            "bootstrap",
            bootstrap_eval(
                "(module :module-function-read :export [f] (defn f [] 42)) module-function-read/f",
            ),
        ),
        (
            "vm",
            vm_eval(
                "(module :module-function-read :export [f] (defn f [] 42)) module-function-read/f",
            ),
        ),
    ] {
        assert!(
            result.is_err(),
            "{face}: a function export must not enter the value slot"
        );
    }
    for (face, result) in [
        (
            "bootstrap",
            bootstrap_eval(
                "(module :module-value-head :export [f] (def f (fn [] 42))) (module-value-head/f)",
            ),
        ),
        (
            "vm",
            vm_eval(
                "(module :module-value-head :export [f] (def f (fn [] 42))) (module-value-head/f)",
            ),
        ),
    ] {
        let error = result.expect_err(face);
        assert!(error.contains("funcall"), "{face}: {error}");
    }
    assert_both(
        "(module :module-value-call :export [f] (def f (fn [] 42))) (funcall module-value-call/f)",
        "Integer(42)",
    );
}

#[test]
fn warmed_function_reference_observes_outer_redefinition() {
    assert_both(
        "(let [] (defn changing [x] (+ x 1)) (defn call-changing [x] (changing x)) (call-changing 4) (defn changing [x] (+ x 2)) (call-changing 4))",
        "Integer(6)",
    );
}

#[test]
fn function_reference_to_a_pending_local_definition_is_typed() {
    for (face, result) in [
        (
            "bootstrap",
            bootstrap_eval("(let [] (funcall #'later) (defn later [] 42))"),
        ),
        (
            "vm",
            vm_eval("(let [] (funcall #'later) (defn later [] 42))"),
        ),
    ] {
        let error = result.expect_err(face);
        assert!(error.contains("uninitialized"), "{face}: {error}");
    }
}

#[test]
fn flet_function_binding_cannot_be_mutated_as_a_value() {
    for (face, result) in [
        ("bootstrap", bootstrap_eval("(flet ((f [x] x)) (set! f 1))")),
        ("vm", vm_eval("(flet ((f [x] x)) (set! f 1))")),
    ] {
        assert!(
            result.is_err(),
            "{face}: set! must reject flet function names"
        );
    }
}

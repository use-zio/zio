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

// ── ADR-087 D1 call-head grammar ─────────────────────────────────────

#[test]
fn fn_and_lambda_heads_stay_direct_calls() {
    assert_both("((fn [x] (* x x)) 5)", "Integer(25)");
    assert_both("((lambda [x] (+ x 1)) 4)", "Integer(5)");
}

#[test]
fn keyword_head_is_a_get_call() {
    assert_both("(:a {:a 42})", "Integer(42)");
    // The map form evaluates exactly once — as get's first argument.
    assert_both(
        "(def kw-hits 0) [(:a (do (set! kw-hits (+ kw-hits 1)) {:a 9})) kw-hits]",
        "Vector([Integer(9), Integer(1)])",
    );
    // A missing key is get's typed refusal, not a nil read.
    for (face, result) in [
        ("bootstrap", bootstrap_eval("(:missing {:a 1})")),
        ("vm", vm_eval("(:missing {:a 1})")),
    ] {
        let error = result.expect_err(face);
        assert!(error.contains("key not found"), "{face}: {error}");
    }
}

#[test]
fn keyword_head_takes_exactly_one_argument() {
    for (face, source) in [
        ("bootstrap", "(:a)"),
        ("bootstrap", "(:a {:a 1} 2)"),
        ("vm", "(:a)"),
        ("vm", "(:a {:a 1} 2)"),
    ] {
        let result = if face == "bootstrap" {
            bootstrap_eval(source)
        } else {
            vm_eval(source)
        };
        let error = result.expect_err(&format!("{face}: {source}"));
        assert!(
            error.contains("exactly one argument"),
            "{face}: {source} -> {error}"
        );
    }
}

#[test]
fn compound_value_heads_are_typed_rejections_with_funcall_hint() {
    for (face, source) in [
        ("bootstrap", "(defn ten [x] x) ((identity #'ten) 3)"),
        ("bootstrap", "([1 2 3] 0)"),
        ("bootstrap", "(defn mk [k] (fn [x] (+ x k))) ((mk 10) 5)"),
        ("vm", "(defn ten [x] x) ((identity #'ten) 3)"),
        ("vm", "([1 2 3] 0)"),
        ("vm", "(defn mk [k] (fn [x] (+ x k))) ((mk 10) 5)"),
    ] {
        let result = if face == "bootstrap" {
            bootstrap_eval(source)
        } else {
            vm_eval(source)
        };
        let error = result.expect_err(&format!("{face}: {source}"));
        assert!(
            error.contains("funcall"),
            "{face}: {source} must carry the funcall hint: {error}"
        );
    }
}

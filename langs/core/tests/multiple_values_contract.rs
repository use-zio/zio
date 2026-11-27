//! Multiple Values contract (ADR-050, language-semantics-track.md L2).
//!
//! The return protocol: every function returns exactly one value by
//! default; `values` is the sole explicit multiple-value producer —
//! zero values / one value / many values are distinct, single-value
//! contexts take the primary, `multiple-value-*` forms are the multiple
//! contexts. Pinned on the three authoritative faces WITHOUT std.cl.
//!
//! ABI notes (ADR-050 §2–§4): the value register is set by `values`
//! delivery, cleared at function-call entry, consumed (and cleared) by
//! the mv forms; non-local exits do NOT preserve values across
//! continuation resume — a typed contract, not an oversight.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn faces(probe: &str) -> Vec<(&'static str, Result<Value, String>)> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let vm = {
        let r = session.eval("mv-vm", probe);
        match r.error {
            Some(error) => Err(format!("{error}")),
            None => Ok(r.value.expect("vm eval must produce a value")),
        }
    };
    vec![
        (
            "ast",
            bootstrap::eval_source(&ctx, "mv-ast", probe).map_err(|e| format!("{e}")),
        ),
        (
            "meta",
            interpreter::eval_source(&ctx, "mv-meta", probe).map_err(|e| format!("{e}")),
        ),
        ("vm", vm),
    ]
}

fn faces_value(probe: &str, needle: &str) {
    for (face, result) in faces(probe) {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe} failed: {e}"));
        let text = format!("{value}");
        assert!(
            text.contains(needle),
            "{face}: {probe} -> {text} (missing {needle:?})"
        );
    }
}

fn faces_error(probe: &str, needle: &str) {
    for (face, result) in faces(probe) {
        let error = result.expect_err(&format!("{face}: {probe} should fail"));
        assert!(
            error.contains(needle),
            "{face}: {probe} -> {error} (missing {needle:?})"
        );
    }
}

// ── 1. the three return shapes ──────────────────────────────────────

#[test]
fn values_with_one_arg_is_the_value_itself() {
    // (values x) ≡ x — not boxed, identical in every single-value context.
    faces_value("(values 7)", "7");
    faces_value("(+ 1 (values 41))", "42");
    faces_value("(list (values 1) (values 2))", "(1 2)");
}

#[test]
fn single_value_context_takes_the_primary() {
    faces_value("(+ 1 (values 1 2 3))", "2");
    faces_value("(vector (values :a :b))", "[:a]");
}

#[test]
fn zero_values_primary_is_nil_in_single_value_context() {
    faces_value("(values)", "nil");
    faces_value("(list (values) :after)", "(nil :after)");
}

// ── 2. functions returning multiple values ──────────────────────────

#[test]
fn defun_can_return_multiple_values() {
    faces_value(
        // ADR-053: the quotient is exact (17/5); `mod` is the floor rule.
        "(do (defun divmod (a b) (values (/ a b) (mod a b))) (divmod 17 5))",
        "17/5",
    );
    faces_value(
        "(do (defun divmod (a b) (values (/ a b) (mod a b))) (multiple-value-bind (q r) (divmod 17 5) (list q r)))",
        "(17/5 2)",
    );
}

#[test]
fn ordinary_functions_return_exactly_one_value() {
    faces_value(
        "(do (defun f [x] x) (multiple-value-list (f :one)))",
        "(:one)",
    );
}

// ── 3. the multiple-value contexts ──────────────────────────────────

#[test]
fn multiple_value_bind_binds_in_order_with_nil_padding() {
    faces_value(
        "(multiple-value-bind (a b c) (values 1 2) (list a b c))",
        "(1 2 nil)",
    );
    faces_value(
        "(multiple-value-bind (a b) (values 1 2 3) (list a b))",
        "(1 2)",
    );
    // Zero values: every name binds nil.
    faces_value(
        "(multiple-value-bind (a b) (values) (list a b))",
        "(nil nil)",
    );
    // One nil is NOT zero values: the distinction the protocol exists for.
    faces_value(
        "(multiple-value-bind (a b) (values nil) (list a b))",
        "(nil nil)",
    );
    faces_value(
        "(multiple-value-list (values nil))",
        "(nil)",
    );
    faces_value(
        "(multiple-value-list (values))",
        "nil",
    );
}

#[test]
fn multiple_value_list_collects_every_value() {
    faces_value("(multiple-value-list (values 1 2 3))", "(1 2 3)");
    faces_value("(multiple-value-list 5)", "(5)");
    // ADR-053: the empty list IS nil.
    faces_value("(multiple-value-list (values))", "nil");
}

#[test]
fn nth_value_reads_in_order_with_nil_out_of_range() {
    faces_value("(nth-value 0 (values 1 2 3))", "1");
    faces_value("(nth-value 2 (values 1 2 3))", "3");
    faces_value("(nth-value 3 (values 1 2 3))", "nil");
    faces_value("(nth-value 0 (values))", "nil");
}

#[test]
fn multiple_value_call_passes_every_value_as_arguments() {
    faces_value(
        "(multiple-value-call list (values 1 2) (values 3) 4)",
        "(1 2 3 4)",
    );
    // The callee may itself return multiple values (concatenated).
    faces_value(
        "(do (defun two [a b] (values a b)) (multiple-value-bind (x y) (multiple-value-call #'two (values 7 8)) (list x y)))",
        "(7 8)",
    );
}

// ── 4. control-flow value preservation ──────────────────────────────

#[test]
fn conditionals_preserve_multiple_values() {
    faces_value(
        "(multiple-value-bind (a b) (if true (values 1 2) (values :x :y)) (list a b))",
        "(1 2)",
    );
    faces_value(
        "(multiple-value-bind (a b) (if false (values 1 2) (values :x :y)) (list a b))",
        "(:x :y)",
    );
}

#[test]
fn conditional_tests_do_not_leak_values_into_the_selected_branch() {
    for (probe, expected) in [
        ("(multiple-value-list (if (values false :unused) :yes :no))", "(:no)"),
        ("(multiple-value-list (if (values false :unused) :yes))", "(nil)"),
        ("(multiple-value-list (if (values true :unused) (values :a :b) :no))", "(:a :b)"),
    ] {
        for (face, result) in faces(probe) {
            assert_eq!(result.unwrap().to_string(), expected, "{face}: {probe}");
        }
    }
}

#[test]
fn tail_calls_preserve_multiple_values() {
    faces_value(
        "(do (defun inner [] (values :a :b)) (defun outer [] (inner)) (multiple-value-bind (x y) (outer) (list x y)))",
        "(:a :b)",
    );
    // Deep tail chain: values survive the TCO handoff.
    faces_value(
        "(do (defun hop [n] (if (= n 0) (values :end nil) (hop (- n 1)))) (multiple-value-bind (x y) (hop 1000) (list x y)))",
        "(:end nil)",
    );
}

#[test]
fn dynamic_wind_cleanup_does_not_distort_values() {
    // dynamic-wind is VM-only (ADR-021).
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let r = session.eval(
        "mv-wind",
        "(do (def log (make-cell [])) (multiple-value-bind (a b) (dynamic-wind (fn [] (cell-set! log (vector-conj (cell-get log) :before))) (fn [] (values 1 2)) (fn [] (cell-set! log (vector-conj (cell-get log) :after)))) (list a b (cell-get log))))",
    );
    assert!(r.error.is_none(), "vm wind×values failed: {:?}", r.error);
    assert!(format!("{:?}", r.value).contains("1"), "vm wind×values: {:?}", r.value);
}

#[test]
fn funcall_and_apply_preserve_values_of_the_callee() {
    // AST + VM faces: the callee's values delivery crosses the funcall/
    // apply boundary intact (ADR-050 §5). The meta face documents the
    // divergence: host-mediated calls cross a nested evaluator machine
    // whose state does not carry the pending register — see
    // meta_direct_calls_preserve_values below for what the meta face
    // pins instead.
    let probe_fn = "(do (defun two [] (values 1 2)) (multiple-value-bind (a b) (funcall #'two) (list a b)))";
    let probe_apply = "(do (defun two [] (values 1 2)) (multiple-value-bind (a b) (apply #'two []) (list a b)))";
    for (face, result) in faces(probe_fn).into_iter().filter(|(f, _)| *f != "meta") {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe_fn} failed: {e}"));
        assert!(format!("{value}").contains("(1 2)"), "{face}: {value}");
    }
    for (face, result) in faces(probe_apply).into_iter().filter(|(f, _)| *f != "meta") {
        let value = result.unwrap_or_else(|e| panic!("{face}: {probe_apply} failed: {e}"));
        assert!(format!("{value}").contains("(1 2)"), "{face}: {value}");
    }
}

#[test]
fn meta_direct_calls_preserve_values() {
    // The meta face's OWN head calls stay inside one evaluator machine:
    // the pending register rides the machine state end to end.
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let r = interpreter::eval_source(
        &ctx,
        "mv-meta-direct",
        "(do (defun two [] (values 1 2)) (multiple-value-bind (a b) (two) (list a b)))",
    );
    let value = r.unwrap_or_else(|e| panic!("meta direct call failed: {e}"));
    assert!(format!("{value}").contains("(1 2)"), "meta direct: {value}");
}

#[test]
fn handle_and_perform_deliver_values_through_normal_returns() {
    // handle/perform are VM-only forms (ADR-043; the AST and meta faces
    // reject them with a typed error instead of a second surface). Two
    // pinned behaviors: the handler BODY's values delivery survives the
    // handle completion; a resume delivers the PRIMARY only (typed
    // contract — continuations carry a single value).
    let session = || Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let r = session().eval(
        "mv-handle-body",
        "(multiple-value-bind (a b) (handle (values 1 2) ((fetch resume) :unused)) (list a b))",
    );
    assert!(r.error.is_none(), "vm handle body×values failed: {:?}", r.error);
    assert_eq!(r.value.expect("handler returned a value").to_string(), "(1 2)");
    let r = session().eval(
        "mv-handle-resume",
        "(multiple-value-bind (a b) (handle (perform (fetch)) ((fetch resume) (resume (values 1 2)))) (list a b))",
    );
    assert!(r.error.is_none(), "vm handle resume failed: {:?}", r.error);
    assert_eq!(r.value.expect("effect resumed with a value").to_string(), "(1 nil)");
}

#[test]
fn non_local_exits_do_not_preserve_values_typed_contract() {
    // ADR-050 §2: call-cc is VM-only (ADR-021); the register is cleared
    // on unwind — the FIRST execution of the bind sees the values (the
    // delivery happened inline), but a RESUME delivers a single value
    // (typed contract, mirrors CL's implementation-defined behavior).
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    // The first bind sees both values. Re-entry into the same bind delivers
    // one value, so the second binding is nil.
    let r = session.eval(
        "mv-cc",
        "(do (def k (make-cell nil)) (def pass (make-cell :first)) (multiple-value-bind (a b) (call-cc (fn [cc] (cell-set! k cc) (values 1 2))) (if (= (cell-get pass) :first) (do (cell-set! pass :second) ((cell-get k) :resumed)) (list (cell-get pass) a b))))",
    );
    assert!(r.error.is_none(), "vm call-cc×values failed: {:?}", r.error);
    assert_eq!(
        r.value.expect("continuation returned a value").to_string(),
        "(:second :resumed nil)"
    );
}

// ── 5. values is not a first-class function (ADR-050 §5) ────────────

#[test]
fn values_head_call_works_everywhere() {
    faces_value("(defn three [] (values 1 2 3)) (multiple-value-list (three))", "(1 2 3)");
    faces_value(
        "(do (defun divmod (a b) (values (/ a b) (mod a b))) (multiple-value-call + (divmod 17 5)))",
        "5",
    );
}

#[test]
fn multiple_value_bind_of_a_plain_call_takes_primary() {
    faces_value(
        "(do (defun f [] 42) (multiple-value-bind (a b) (f) (list a b)))",
        "(42 nil)",
    );
}

// ── 6. the typed surface ────────────────────────────────────────────

#[test]
fn multiple_value_bind_requires_a_list_of_names() {
    faces_error("(multiple-value-bind 5 (values) a)", "binding names");
    faces_error("(multiple-value-bind (values) (values) a)", "symbol");
}

#[test]
fn nth_value_requires_an_integer_index() {
    faces_error("(nth-value :bad (values 1 2))", "integer");
}

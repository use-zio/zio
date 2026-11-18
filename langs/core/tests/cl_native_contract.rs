//! CL native semantics contract (ADR-044 L1 增补注, 2026-11-18).
//!
//! flet/labels are native special forms on all three faces; std.cl's
//! shadowing macros are retired. Everything in this file runs WITHOUT
//! loading std.cl — the acceptance bar from language-semantics-track.md
//! is that the native forms pass their contract on their own, and a
//! compat-layer regression can never mask a native one again (the retired
//! macros were "same name, different behavior" on the compile and meta
//! faces: letfn value-slot expansion, no recursion promise, and the
//! compile face's reserve-all flet diverging from the AST face's flet
//! isolation).
//!
//! Matrix:
//! 1. flet isolation: closures capture the OUTER scope — self and sibling
//!    head-calls inside a flet closure fall through (CL flet); the BODY
//!    sees every binding.
//! 2. labels recursion: self, mutual and forward head-calls resolve
//!    through the labels scope at call time.
//! 3. Function-slot nature: `#'name` reads a local binding; a bare name
//!    in value position is a typed rejection with the `#'` hint; an
//!    outer `let` value binding does not shadow a local head call
//!    (Lisp-2 for local function bindings, like defun).
//! 4. Params: the same three-state dispatch as defun — vector, clause
//!    list (multi-arity), paren lambda-list (&optional/&rest/&key with
//!    the typed diagnostics from lambda_list_contract).
//! 5. `lambda` is the permanent CL-style alias of `fn` (three-state
//!    params), reachable from head position, `#'…` and `(function …)`.
//! 6. Typing: non-list specs and non-symbol names are typed rejections.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn faces(probe: &str) -> Vec<(&'static str, Result<Value, String>)> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let vm = {
        let r = session.eval("cl-native-vm", probe);
        match r.error {
            Some(error) => Err(format!("{error}")),
            None => Ok(r.value.expect("vm eval must produce a value")),
        }
    };
    vec![
        (
            "ast",
            bootstrap::eval_source(&ctx, "cl-native-ast", probe).map_err(|e| format!("{e}")),
        ),
        (
            "meta",
            interpreter::eval_source(&ctx, "cl-native-meta", probe).map_err(|e| format!("{e}")),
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

// ── 1. flet isolation ───────────────────────────────────────────────

#[test]
fn flet_body_sees_every_binding() {
    faces_value(
        "(flet ((f (x) (+ x 1)) (g (y) (* y 2))) (list (f 1) (g 3)))",
        "(2 6)",
    );
}

#[test]
fn flet_closure_cannot_see_itself_or_siblings() {
    // A flet closure falling through to a global defun of the same name is
    // the CL story: the isolation means the head-call resolves OUTSIDE the
    // flet scope. The global helper makes the fallthrough observable.
    faces_value(
        "(do (defun helper [n] (* n 100)) (flet ((f (x) (+ x (helper 1)))) (f 1)))",
        "101",
    );
    // A flet closure referring to a sibling name that has NO global
    // binding is a typed rejection at call time, not infinite regress.
    faces_error(
        "(flet ((f (x) (g x)) (g (y) y)) (f 1))",
        "symbol not found: g",
    );
}

#[test]
fn flet_body_head_call_shadows_a_global_defun() {
    // The BODY (not the closures) sees the local binding in head position:
    // a local flet name shadows a global defun of the same name.
    faces_value(
        "(do (defun h [n] :global) (flet ((h (n) :local)) (h 0)))",
        ":local",
    );
}

// ── 2. labels recursion ─────────────────────────────────────────────

#[test]
fn labels_self_recursion_works() {
    faces_value(
        "(labels ((fact [n] (if (< n 2) 1 (* n (fact (- n 1)))))) (fact 5))",
        "120",
    );
}

#[test]
fn labels_mutual_and_forward_recursion_work() {
    faces_value(
        "(labels ((ev? [n] (if (= n 0) true (od? (- n 1)))) (od? [n] (if (= n 0) false (ev? (- n 1))))) (od? 9))",
        "true",
    );
}

#[test]
fn labels_closure_with_paren_lambda_list_recurses() {
    faces_value(
        "(labels ((pow (b &optional (e 2)) (if (< e 1) 1 (* b (pow b (- e 1)))))) (list (pow 3) (pow 3 3)))",
        "(9 27)",
    );
}

// ── 3. function-slot nature ─────────────────────────────────────────

#[test]
fn local_bindings_are_function_slot_values() {
    // #'name reads the local binding; a bare name in value position is a
    // typed rejection in the symbol-not-found catch category. The AST
    // face carries the FunctionHint message; the VM/meta faces reject
    // without the hint (a frame-slot name's hint would need compile-time
    // metadata on the [:global] load — the defun case, whose hint comes
    // from the runtime global function slot, is pinned in lisp2_contract).
    faces_value(
        "(flet ((f (x) x)) (funcall #'f :via-function))",
        ":via-function",
    );
    for (face, result) in faces("(flet ((f (x) x)) (funcall f :bare))") {
        let error = result.expect_err(&format!("{face}: value position must reject"));
        assert!(
            error.contains("names a function") || error.contains("not found: f"),
            "{face}: {error}"
        );
    }
}

#[test]
fn outer_value_binding_does_not_shadow_a_local_head_call() {
    // Lisp-2 for local function bindings: a lexical value of the same
    // name does not take over the head position inside the body.
    faces_value(
        "(do (defun h [n] :global) (flet ((h (n) :local)) (let [h 42] (h 0))))",
        ":local",
    );
}

// ── 4. three-state params ───────────────────────────────────────────

#[test]
fn vector_params_still_work() {
    faces_value("(flet ((f [x y] (+ x y))) (f 1 2))", "3");
}

#[test]
fn clause_specs_dispatch_multi_arity() {
    faces_value(
        "(labels ((f ([x] (* x 10)) ([x y] (+ x y)))) (list (f 3) (f 3 4)))",
        "(30 7)",
    );
    // labels recursion through the clause dispatcher.
    faces_value(
        "(labels ((down ([n] (if (< n 1) nil (cons n (down (- n 1))))))) (down 3))",
        "(3 2 1)",
    );
}

#[test]
fn paren_lambda_list_params_with_defaults_and_keys() {
    faces_value("(flet ((f (x &optional (y 2)) (+ x y))) (f 1))", "3");
    faces_value("(flet ((f (x &rest r) (list x r))) (f 1 2 3))", "(1 (2 3))");
    faces_value(
        "(labels ((k (x &key (b 5)) (list x b))) (list (k 1 :b 9) (k 1)))",
        "((1 9) (1 5))",
    );
    // The typed diagnostics fire inside local bindings too.
    faces_error("(flet ((f (x y) (+ x y))) (f 1))", "missing-required-arg");
    faces_error(
        "(flet ((f (x &optional (y 2)) x)) (f 1 2 3))",
        "too-many-args",
    );
    faces_error(
        "(flet ((f (&key a) a)) (f :b 1))",
        "invalid-keyword-arg",
    );
}

// ── 5. lambda alias ─────────────────────────────────────────────────

#[test]
fn lambda_calls_from_head_position() {
    faces_value("((lambda (x) (* x 2)) 21)", "42");
    faces_value("((lambda [x] (+ x 1)) 5)", "6");
}

#[test]
fn lambda_is_a_function_value_through_every_door() {
    faces_value("(funcall #'(lambda (x) (* x 2)) 21)", "42");
    faces_value("((function (lambda [x] (+ x 1))) 5)", "6");
    faces_value("(map (lambda [x] (* x x)) [1 2 3])", "(1 4 9)");
}

#[test]
fn lambda_takes_the_paren_lambda_list() {
    faces_value(
        "((lambda (x &optional (m 10)) (* x m)) 3)",
        "30",
    );
    faces_error(
        "((lambda (x &optional (m 10)) (* x m)) 3 4 5)",
        "too-many-args",
    );
}

// ── 6. typing ───────────────────────────────────────────────────────

#[test]
fn non_list_specs_are_typed_rejections() {
    faces_error("(labels \"nope\")", "specs must be");
    faces_error("(flet 5)", "specs must be");
    faces_error("(labels ((42 [x] x)) x)", "requires a symbol");
}

#[test]
fn nested_labels_shadow_inward() {
    faces_value(
        "(labels ((f [x] :outer)) (labels ((f [x] :inner)) (f 0)))",
        ":inner",
    );
}

#[test]
fn flet_and_labels_bodies_allow_multiple_forms() {
    faces_value(
        "(flet ((f [x] (* x 2))) nil (f 4))",
        "8",
    );
    faces_value("(labels ((f [x] x)) (f :last))", ":last");
}

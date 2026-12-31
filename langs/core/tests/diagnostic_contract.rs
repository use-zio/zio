//! ADR-013 contract: structured diagnostic error codes, stable categories,
//! actionable repair hints, and RFC-8259 JSON serialization on `EvalError`.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;

fn vm_err(src: &str) -> zio_core::error::EvalError {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("ctx");
    bytecode::run_source(&ctx, "diag.zio", src).expect_err("expected error")
}

#[test]
fn compiler_diagnostics_expose_stable_codes_hints_and_json() {
    let err = vm_err(
        "(module app/open (edition 1) (typecheck :strict))\n\
         (defun g () 1)\n\
         (defun f () (declare (effects ())) (g))\n\
         (def main (f))",
    );
    assert_eq!(err.diagnostic_code(), "ZIO-E108");
    assert_eq!(err.diagnostic_category(), "open-effect-call");
    assert!(
        err.diagnostic_hint()
            .as_deref()
            .is_some_and(|h| h.contains(":effects")),
        "expected :effects hint, got: {:?}",
        err.diagnostic_hint()
    );
    let json = err.to_diagnostic_json(Some("app/open.zio"));
    assert!(json.contains("\"code\":\"ZIO-E108\""), "{json}");
    assert!(json.contains("\"category\":\"open-effect-call\""), "{json}");
    assert!(json.contains("\"file\":\"app/open.zio\""), "{json}");
    assert!(json.contains("\"hint\":"), "{json}");

    let err_export = vm_err(
        "(module app/exp (edition 1) (typecheck :strict) (export [f]))\n\
         (defun f (x) x)",
    );
    assert_eq!(err_export.diagnostic_code(), "ZIO-E109");
    assert_eq!(err_export.diagnostic_category(), "undeclared-export");
    assert!(err_export.diagnostic_hint().is_some());

    let err_type = vm_err(
        r#"(module app/tm (edition 1) (typecheck :strict))
           (declare #'need-int (Fn [Int] Int))
           (defun need-int (x) x)
           (defun bad () (need-int "oops"))"#,
    );
    assert_eq!(err_type.diagnostic_code(), "ZIO-E110");
    assert_eq!(err_type.diagnostic_category(), "type-mismatch");
    assert!(
        err_type
            .diagnostic_hint()
            .as_deref()
            .is_some_and(|h| h.contains("declare")),
        "expected declare hint, got: {:?}",
        err_type.diagnostic_hint()
    );
    let json_type = err_type.to_diagnostic_json(Some("app/tm.zio"));
    assert!(json_type.contains("\"code\":\"ZIO-E110\""), "{json_type}");
    assert!(
        json_type.contains("\"category\":\"type-mismatch\""),
        "{json_type}"
    );
    assert!(json_type.contains("\"hint\":"), "{json_type}");
}

#[test]
fn runtime_and_lisp2_errors_expose_stable_codes_and_hints() {
    let fn_hint = vm_err("(defun inc (x) (+ x 1)) inc");
    assert_eq!(fn_hint.diagnostic_code(), "ZIO-E002");
    assert_eq!(fn_hint.diagnostic_category(), "lisp2-namespace-hint");
    assert!(
        fn_hint
            .diagnostic_hint()
            .as_deref()
            .is_some_and(|h| h.contains("#'inc")),
        "got: {:?}",
        fn_hint.diagnostic_hint()
    );

    let div_zero = vm_err("(/ 1 0)");
    assert_eq!(div_zero.diagnostic_code(), "ZIO-E008");
    assert_eq!(div_zero.diagnostic_category(), "division-by-zero");

    let arity = vm_err("(defun pair (a b) (+ a b)) (pair 1)");
    assert_eq!(arity.diagnostic_code(), "ZIO-E007");
    assert_eq!(arity.diagnostic_category(), "wrong-arg-count");
}

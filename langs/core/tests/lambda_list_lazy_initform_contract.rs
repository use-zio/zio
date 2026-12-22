//! Phase 1 lazy lambda-list initform contracts (ADR-087).

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn eval_both(src: &str) -> [Result<Value, String>; 2] {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let bootstrap =
        bootstrap::eval_source(&ctx, "lambda-lazy.zio", src).map_err(|error| format!("{error}"));
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let result = session.eval("lambda-lazy.zio", src);
    let vm = match result.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(result.value.expect("VM evaluation must produce a value")),
    };
    [bootstrap, vm]
}

fn assert_both(src: &str, expected: &str) {
    for (face, result) in ["bootstrap", "vm"].into_iter().zip(eval_both(src)) {
        let value = result.unwrap_or_else(|error| panic!("{face}: {error}"));
        assert_eq!(format!("{value:?}"), expected, "{face}");
    }
}

#[test]
fn supplied_optional_and_key_arguments_do_not_evaluate_initforms() {
    assert_both(
        "(def hits 0) (defun f (&optional (x (do (set! hits (+ hits 1)) 1))) [x hits]) (defun g (&key (y (do (set! hits (+ hits 1)) 2))) [y hits]) [(f 8) (g :y 9)]",
        "Vector([Vector([Integer(8), Integer(0)]), Vector([Integer(9), Integer(0)])])",
    );
}

#[test]
fn later_initforms_can_read_earlier_parameters() {
    assert_both(
        "(defun f (&optional (x 3) (y (+ x 4))) [x y]) (defun g (&key (x 3) (z (+ x 9))) [x z]) [(f) (g)]",
        "Vector([Vector([Integer(3), Integer(7)]), Vector([Integer(3), Integer(12)])])",
    );
}

#[test]
fn initform_lowering_is_hygienic_under_get_and_count_shadowing() {
    assert_both(
        "(let ((get 0) (count 1)) (+ ((fn (x &optional (y 9)) (+ x y)) 2) ((fn (x &key (z 12)) (+ x z)) 2)))",
        "Integer(25)",
    );
}

#[test]
fn combining_optional_and_key_is_refused_at_definition() {
    for (face, res) in ["bootstrap", "vm"]
        .into_iter()
        .zip(eval_both("(defun f (a &optional b &key k) [a b k])"))
    {
        let err = res.expect_err(&format!("{face} must reject &optional + &key"));
        assert!(
            err.to_string()
                .contains("&optional and &key cannot be combined"),
            "{face}: unexpected error {err}"
        );
    }
}

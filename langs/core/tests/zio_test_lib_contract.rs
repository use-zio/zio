//! End-to-end contract tests for `libs/std/src/test.zio` (ADR-016: native tests,
//! inline `expect` snapshot assertions, `expect-error`, and Effect Mock `with-mock`).

use std::path::PathBuf;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::value::Value;

fn libs_ctx() -> zio_core::context::EvalContext {
    let libs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../libs");
    let roots = ModuleRoots::new(vec![libs_dir]).expect("libs module roots");
    bootstrap::language_context(roots).expect("language context")
}

fn eval_with_libs(name: &str, src: &str) -> Result<Value, String> {
    let ctx = libs_ctx();
    bytecode::run_source(&ctx, name, src).map_err(|e| format!("{e}"))
}

#[test]
fn zio_test_expect_passes_and_returns_actual_value() {
    let program = r#"
(require [std/test :refer [expect expect-true expect-false]])

(let ((sum (expect (+ 20 22) 42))
      (vec (expect [1 2 3] [1 2 3]))
      (s   (expect #(1 2) #(2 1))))
  (expect-true (= sum 42))
  (expect-false (= sum 0))
  [sum (count vec) (count s)])
"#;
    let val = eval_with_libs("expect-pass", program).expect("expect pass");
    let Value::Vector(items) = val else {
        panic!("expected vector, got {val:?}");
    };
    assert_eq!(items[0], Value::Integer(42));
    assert_eq!(items[1], Value::Integer(3));
    assert_eq!(items[2], Value::Integer(2));
}

#[test]
fn zio_test_expect_failure_and_expect_error() {
    let program = r#"
(require [std/test :refer [expect expect-error]])

(let ((err1 (expect-error (expect (+ 1 2) 99)))
      (err2 (expect-error (/ 1 0))))
  [(not (nil? err1)) (not (nil? err2))])
"#;
    let val = eval_with_libs("expect-err", program).expect("expect error");
    let Value::Vector(items) = val else {
        panic!("expected vector, got {val:?}");
    };
    assert_eq!(items[0], Value::Boolean(true));
    assert_eq!(items[1], Value::Boolean(true));
}

#[test]
fn zio_test_with_mock_intercepts_effects_deterministically() {
    let program = r#"
(require [std/test :refer [expect with-mock]])

(defun fetch-greeting ()
  (let ((user (perform :clock/user))
        (ts   (perform :clock/now)))
    (str "hello " user "@" ts)))

(with-mock ((:clock/user () (resume "zio"))
            (:clock/now  () (resume 2026)))
  (expect (fetch-greeting) "hello zio@2026"))
"#;
    let val = eval_with_libs("effect-mock", program).expect("effect mock");
    assert_eq!(val, Value::String("hello zio@2026".into()));
}

#[test]
fn zio_test_deftest_and_run_suite_structured_report() {
    let program = r#"
(require [std/test :refer [expect deftest run-suite]])

(deftest test-math
  (expect (* 6 7) 42))

(deftest test-broken
  (expect (+ 1 1) 3))

(let ((report (run-suite [[:math #'test-math]
                          [:broken #'test-broken]])))
  [(get report :total)
   (get report :passed)
   (get report :failed)
   (get (get (get report :failures) 0) :name)])
"#;
    let val = eval_with_libs("run-suite", program).expect("run suite");
    let Value::Vector(items) = val else {
        panic!("expected vector, got {val:?}");
    };
    assert_eq!(items[0], Value::Integer(2));
    assert_eq!(items[1], Value::Integer(1));
    assert_eq!(items[2], Value::Integer(1));
    assert_eq!(items[3], Value::Keyword("broken".into()));
}

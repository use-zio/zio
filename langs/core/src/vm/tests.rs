//! `crate::vm` behavioral tests (moved verbatim from the former
//! monolithic `bytecode.rs`).

use crate::context::EvalContext;
use crate::value::Value;

use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootstrap;
    use im::Vector;
    use std::sync::Arc;

    fn ctx() -> EvalContext {
        bootstrap::language_context(crate::bootstrap::ModuleRoots::empty()).unwrap()
    }

    #[test]
    fn empty_program() {
        let c = ctx();
        let v = run_source(&c, "t", "").unwrap();
        assert_eq!(v, Value::Nil);
    }

    #[test]
    fn trivial_top_level() {
        let c = ctx();
        let v = run_source(&c, "t", "(+ 1 2)").unwrap();
        assert_eq!(v, Value::Integer(3));
    }

    #[test]
    fn defun_and_call() {
        let c = ctx();
        let v = run_source(&c, "t", "(defun sq (x) (* x x)) (sq 7)").unwrap();
        assert_eq!(v, Value::Integer(49));
    }

    #[test]
    fn closure_capture() {
        let c = ctx();
        let src = "
            (defun mk (k) (fn (x) (+ x k)))
            (def a (mk 10))
            (call a 5)
        ";
        let v = run_source(&c, "t", src).unwrap();
        assert_eq!(v, Value::Integer(15));
    }

    #[test]
    fn tail_recursive_loop() {
        let c = ctx();
        let src = "
            (defun loop1 (n) (if (= n 0) 42 (loop1 (- n 1))))
            (loop1 1000)
        ";
        let v = run_source(&c, "t", src).unwrap();
        assert_eq!(v, Value::Integer(42));
    }

    #[cfg(feature = "json")]
    #[test]
    fn map_literal() {
        let c = ctx();
        let v = run_source(&c, "t", "(get {:a 1 :b 2} :a)").unwrap();
        assert_eq!(v, Value::Integer(1));
    }

    #[cfg(feature = "json")]
    #[test]
    fn vector_literal() {
        let c = ctx();
        let v = run_source(&c, "t", "(get [10 20 30] 1)").unwrap();
        assert_eq!(v, Value::Integer(20));
    }

    #[cfg(feature = "json")]
    #[test]
    fn compile_and_execute() {
        let c = ctx();
        let module = compile_source(&c, "t", "(defun id (x) x) (id 99)").unwrap();
        // The module value shape (Value::Map) round-trips through serialize.
        let s = serialize_module(&module).unwrap();
        let restored = deserialize_module(&s).unwrap();
        let _out = execute_module(&c, &restored).unwrap();
    }

    #[cfg(feature = "json")]
    #[test]
    fn wire_format_keyword_preserved() {
        let c = ctx();
        // A constant map with a keyword key must come back as a Keyword,
        // never as a String. The check is on the executed result, not on
        // the module map: the wire form is normalized (key order, and the
        // entry name the wire does not carry), so comparing raw maps
        // would be asserting that the encoder is lossless in a way it is
        // deliberately not.
        let module = compile_source(&c, "t", "(def x {:name 1}) x").unwrap();
        let before = execute_module(&c, &module).unwrap();
        let wire = serialize_module(&module).unwrap();
        let restored = deserialize_module(&wire).unwrap();
        let after = execute_module(&c, &restored).unwrap();
        assert_eq!(
            before, after,
            "wire round-trip changed what the module does"
        );
    }

    #[test]
    fn fuel_is_charged() {
        let c = ctx();
        c.set_step_ceiling(50);
        let res = run_source(&c, "t", "(loop ((n 0)) (if (= n 1000) n (recur (+ n 1))))");
        assert!(res.is_err(), "fuel ceiling should have stopped execution");
    }

    #[test]
    fn fuel_charged_on_the_same_engine() {
        // Compilation is charged on the same engine as execution (the
        // stage-0 frontend runs interpreted), so the ceiling here covers
        // the frontend's work for a small unit; `fuel_is_charged` above
        // already proves a long loop blows a tight ceiling. (Renamed from
        // `fuel_charged_per_instruction` by the P-4 contract revision: the
        // VM dispatch loop meters fuel in blocks of FUEL_BLOCK, so the
        // per-instruction granularity the old name pinned is no longer the
        // observable — see docs/plan/history/audit-remediation.md P-4.)
        let c = ctx();
        c.set_step_ceiling(1_000_000);
        let v = run_source(&c, "t", "(defun id (x) x) (id 7)").unwrap();
        assert!(c.steps_spent() > 0);
        assert_eq!(v, Value::Integer(7));
    }

    #[test]
    fn fuel_refusal_lands_on_a_block_boundary() {
        // P-4 block charging: the dispatch loop spends FUEL_BLOCK
        // instructions per charge, so a refused run's meter lands on a
        // whole block past the ceiling — not on the exact per-instruction
        // refusal point (ceiling + 1) a per-instruction meter produces.
        // The ceiling is still a ceiling: the run is refused, within one
        // block of slack past the instruction-level point, and cancel and
        // deadline share the same block-latency bound. Compilation runs on
        // a separate engine so the meter below counts VM instructions only.
        let compile_ctx = ctx();
        let module = compile_source(
            &compile_ctx,
            "t",
            "(defun loop1 (n) (if (= n 0) 42 (loop1 (- n 1)))) (loop1 1000)",
        )
        .unwrap();
        let c = ctx();
        let ceiling = 100u64;
        c.set_step_ceiling(ceiling);
        assert!(
            execute_module(&c, &module).is_err(),
            "the ceiling must still refuse the run"
        );
        let spent = c.steps_spent();
        assert_eq!(
            spent % FUEL_BLOCK,
            0,
            "a refused run meters whole blocks: {spent}"
        );
        assert!(
            spent > ceiling,
            "refusal lands past the per-instruction point: {spent} vs {ceiling}"
        );
        assert!(
            spent <= ceiling + FUEL_BLOCK,
            "refusal stays within one block of the ceiling: {spent} vs {ceiling}"
        );
    }

    /// ADR-087 D1: a compound call head is refused at the head position
    /// — before the head expression and any argument evaluate — so an
    /// unreachable branch and a try body behave the same.
    #[test]
    fn compound_call_head_is_refused_at_runtime() {
        let c = ctx();
        let error = run_source(&c, "t", "(defun ten (x) x) ((identity #'ten) 3)").unwrap_err();
        assert!(
            error.to_string().contains("compound call head"),
            "the refusal must be the typed compound-head error: {error}"
        );
        // The head never evaluates: the argument would blow up if it ran.
        let error = run_source(&c, "t", "((error 'head-ran) 1)").unwrap_err();
        assert!(
            !error.to_string().contains("head-ran"),
            "the head expression must not evaluate: {error}"
        );
    }

    /// ADR-096 S6: a keyword is no longer a call head — `(:k m)` does not
    /// read as `(get m :k)` on any face; the main face is `(get m :k)`.
    #[test]
    fn keyword_call_head_is_refused() {
        let c = ctx();
        let error = run_source(&c, "t", "(:a {:a 42})")
            .expect_err("a keyword call head must be refused, not read as a get call");
        assert!(
            !error.to_string().contains("key not found"),
            "the keyword head must not read as a get call: {error}"
        );
        // A missing argument is refused too — there is no arity face left.
        assert!(run_source(&c, "t", "(:a)").is_err());
        // The main face reads the same data.
        assert_eq!(
            run_source(&c, "t", "(get {:a 42} :a)").unwrap(),
            Value::Integer(42)
        );
    }

    /// R-EVAL-10: the compiled face's defconstant — a same-value
    /// redefinition is idempotent, a different value is the typed
    /// rejection the AST face reports.
    #[test]
    fn defconstant_is_idempotent_and_rejects_a_different_value() {
        let c = ctx();
        assert_eq!(
            run_source(
                &c,
                "t",
                "(defconstant limit 100) (defconstant limit 100) limit"
            )
            .unwrap(),
            Value::Integer(100)
        );
        let error =
            run_source(&c, "t", "(defconstant limit 100) (defconstant limit 200)").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("already bound to a different value"),
            "a different value must be refused: {error}"
        );
    }
    /// The validator refuses an out-of-range doc index on
    /// `define-constant` and an out-of-range local slot on
    /// `define-constant-local` — the validator, not a run-time panic.
    #[test]
    fn constant_instructions_validate_their_indexes() {
        use crate::vm::convert::{validate_function, value_to_instruction};

        let mut slots = Vec::new();
        let bad_doc = value_to_instruction(
            &Value::Vector(Arc::new(im::vector![
                Value::Keyword("define-constant".into()),
                Value::String("limit".into()),
                Value::Integer(999),
            ])),
            &mut slots,
        )
        .unwrap();
        let record = FunctionRecord {
            name: None,
            params: Vector::new(),
            rest: None,
            locals: 0,
            state_locals: Vec::new(),
            captures: Vector::new(),
            code: Box::new([bad_doc]),
            debug: Vector::new(),
            doc: None,
            doc_format: None,
        };
        let error = validate_function(&record, 1, 0, 0, 0).unwrap_err();
        assert!(
            error.to_string().contains("doc"),
            "an out-of-range doc index must be refused: {error}"
        );

        let bad_slot = value_to_instruction(
            &Value::Vector(Arc::new(im::vector![
                Value::Keyword("define-constant-local".into()),
                Value::Integer(7),
                Value::String("limit".into()),
            ])),
            &mut slots,
        )
        .unwrap();
        let record = FunctionRecord {
            name: None,
            params: Vector::new(),
            rest: None,
            locals: 1,
            state_locals: Vec::new(),
            captures: Vector::new(),
            code: Box::new([bad_slot]),
            debug: Vector::new(),
            doc: None,
            doc_format: None,
        };
        let error = validate_function(&record, 1, 0, 0, 0).unwrap_err();
        assert!(
            error.to_string().contains("local"),
            "an out-of-range local slot must be refused: {error}"
        );
    }

    #[test]
    fn pause_capture_flushes_the_executed_tail_only() {
        // The capture's freeze-adjacent flush must meter the EXECUTED
        // tail: the in-flight dispatch has not run, and the resume
        // re-executes and charges it there. Pre-charging its tick at the
        // capture double-charges the instruction across the pause — the
        // same accounting root as the reduction freeze's flush (P-4,
        // ADR-092 L0).
        //
        // Deterministic: an ALWAYS-due request makes the capture land at
        // the program's FIRST execution dispatch (no timing), and the
        // resume goes through the loader's own continuation entry
        // (`run_loop_resumed`, exactly what `run_forms` calls), so no
        // re-read or re-bootstrap noise rides the comparison.
        const PROGRAM: &str = "(loop ((n 0)) (if (< n 100) (recur (+ n 1)) n))";
        let c = ctx();
        let plain = run_source(&c, "t", PROGRAM).unwrap();
        let plain_total = c.steps_spent();

        let mut c2 = ctx();
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        c2.observation
            .set_pause_request(std::sync::Arc::new(crate::observer::PauseRequest::new(
                std::sync::Arc::clone(&flag),
            )));
        let state = match run_source(&c2, "t", PROGRAM) {
            Err(crate::error::EvalError::Paused { state, .. }) => *state,
            other => panic!("the always-due pause must capture: {other:?}"),
        };
        // Disarm before resuming: the request is run-scoped (the harness
        // stores the flag down before its resume too), and an always-due
        // request would re-capture the resumed run's first dispatch.
        flag.store(false, std::sync::atomic::Ordering::SeqCst);
        let resumed = run_loop_resumed(&c2, &state.continuation).unwrap();
        assert_eq!(resumed, plain, "the resumed activation finishes the loop");
        assert_eq!(
            c2.steps_spent(),
            plain_total,
            "the paused+resumed run must total exactly the uninterrupted \
             run: a surplus of 1 is the capture flush pre-charging the \
             interrupted dispatch the resume re-executes"
        );
    }

    /// A parsed span-bearing datum must run on the compiled origin path:
    /// the provenance bind reenters the SourceMap during compilation, so
    /// any lock held across `run_forms` deadlocks here, and the datum's
    /// own execution reenters `eval` again (the None-origin face).
    #[test]
    fn eval_datum_with_registered_origin_compiles_and_reenters() {
        let c = ctx();
        let source = "(+ 1 (eval '(+ 40 1)))";
        let id = c.source_map.register("origin.zio".into(), source.into());
        let forms = crate::reader::reader::read_program_with_source(source, id).unwrap();
        let v = eval_datum(&c, "eval", forms.first().unwrap()).unwrap();
        assert_eq!(v, Value::Integer(42));
    }

    #[test]
    fn eval_datum_with_unregistered_origin_refuses() {
        let c = ctx();
        let forms = crate::reader::reader::read_program_with_source(
            "(+ 1 2)",
            crate::span::SourceId(9_999),
        )
        .unwrap();
        let error = eval_datum(&c, "eval", forms.first().unwrap()).unwrap_err();
        assert!(error.to_string().contains("unregistered source"));
    }

    #[test]
    fn self_tail_call_fast_path_respects_dynamic_redefinition() {
        let c = ctx();
        // Warm up the self-tail-call fast path, then redefine the callee and
        // verify the next call observes the new function via env generation.
        let src = r#"
            (defun spin (i) (if (< i 5) (spin (+ i 1)) i))
            (def r1 (spin 0))
            (defun spin (i) (* i 10))
            (def r2 (spin 3))
            [r1 r2]
        "#;
        let v = run_source(&c, "self_tail_redef.zio", src).unwrap();
        assert_eq!(v.to_string(), "[5 30]");
    }

    #[test]
    fn self_tail_call_fast_path_falls_back_on_i64_overflow() {
        let c = ctx();
        let src = r#"
            (defun bump (i) (if (< i 9223372036854775807) (bump (+ i 1)) (bump (+ i 1))))
            (bump 9223372036854775806)
        "#;
        let err = run_source(&c, "self_tail_overflow.zio", src).unwrap_err();
        assert!(err.to_string().contains("integer overflow"), "got: {err}");
    }

    #[test]
    fn prelude_cut42_combinators_collections_maps_effects_and_docs() {
        let c = ctx();
        let src = r#"
            (def non-even? (complement #'even?))
            (def f (comp #'inc (fn (x) (* x 2))))
            (def g (juxt #'inc #'dec (fn (x) (* x x))))
            [
              (call non-even? 3)
              (call non-even? 4)
              (call (comp) 7)
              (call (comp #'inc) 7)
              (call f 5)
              (call g 4)
              (mapv #'inc [1 2 3])
              (mapv #'+ [1 2] [10 20])
              (keep (fn (x) (cond ((= x 2) nil) ((= x 3) false) (else (* x 10)))) [1 2 3 4])
              (remove #'even? [1 2 3 4 5])
              (remove #'even? '(1 2 3 4 5))
              (take-while (fn (x) (< x 4)) [1 2 3 4 1])
              (take-while (fn (x) (< x 4)) '(1 2 3 4 1))
              (drop-while (fn (x) (< x 4)) [1 2 3 4 1])
              (drop-while (fn (x) (< x 4)) '(1 2 3 4 1))
              (distinct [1 2 1 3 2 4])
              (partition-by #'even? [1 3 2 4 5])
              (sort-by #'count ["bbb" "a" "cc"])
              (sort-by #'identity #'> [1 3 2])
              (= (select-keys {:a 1 :b 2 :c 3} [:a :c :z]) {:a 1 :c 3})
              (= (merge-with #'+ {:a 1 :b 2} {:b 3 :c 4} {:a 10}) {:a 11 :b 5 :c 4})
              (= (zipmap [:a :b :c] [1 2]) {:a 1 :b 2})
              (= (map-vals #'inc {:a 1 :b 2}) {:a 2 :b 3})
              ;; Effect perform/resume traverses compiled prelude callbacks
              (handle
                (mapv (fn (x) (+ x (perform :offset x))) [1 2 3])
                (:on :offset (v) k (resume k (* v 10))))
              ;; Every new prelude symbol carries documentation
              (every? (fn (sym) (string? (documentation sym)))
                      '(complement comp juxt mapv keep remove take-while drop-while
                        distinct partition-by sort-by select-keys merge-with zipmap map-vals))
            ]
        "#;
        let v = run_source(&c, "prelude_cut42.zio", src).unwrap();
        let Value::Vector(items) = v else {
            panic!("expected vector, got {v:?}");
        };
        assert_eq!(items[0], Value::Boolean(true));
        assert_eq!(items[1], Value::Boolean(false));
        assert_eq!(items[2], Value::Integer(7));
        assert_eq!(items[3], Value::Integer(8));
        assert_eq!(items[4], Value::Integer(11));
        assert_eq!(items[5].to_string(), "[5 3 16]");
        assert_eq!(items[6].to_string(), "[2 3 4]");
        assert_eq!(items[7].to_string(), "[11 22]");
        assert_eq!(items[8].to_string(), "[10 false 40]");
        assert_eq!(items[9].to_string(), "[1 3 5]");
        assert_eq!(items[10].to_string(), "(1 3 5)");
        assert_eq!(items[11].to_string(), "[1 2 3]");
        assert_eq!(items[12].to_string(), "(1 2 3)");
        assert_eq!(items[13].to_string(), "[4 1]");
        assert_eq!(items[14].to_string(), "(4 1)");
        assert_eq!(items[15].to_string(), "[1 2 3 4]");
        assert_eq!(items[16].to_string(), "[[1 3] [2 4] [5]]");
        assert_eq!(items[17].to_string(), r#"["a" "cc" "bbb"]"#);
        assert_eq!(items[18].to_string(), "[3 2 1]");
        assert_eq!(items[19], Value::Boolean(true));
        assert_eq!(items[20], Value::Boolean(true));
        assert_eq!(items[21], Value::Boolean(true));
        assert_eq!(items[22], Value::Boolean(true));
        assert_eq!(items[23].to_string(), "[11 22 33]");
        assert_eq!(items[24], Value::Boolean(true));
    }

    #[test]
    fn def_function_slot_and_defun_macro_zero_pct() {
        let c = ctx();
        let src = r#"
          (def #'add (fn (a b) (+ a b)))
          (def (function mul) (fn (a b) (* a b)))
          (def #'plus #'add)
          (def #'arity (fn ((x) x) ((x y) (+ x y))))
          (defun sub (a b) (- a b))
          (def local-fact
            (let ()
              (def #'fact (fn (n) (if (<= n 1) 1 (* n (fact (- n 1))))))
              (fact 5)))
          [(add 2 3) (mul 3 4) (plus 10 20) (arity 7) (arity 7 8) (sub 9 4) local-fact]
        "#;
        let v = run_source(&c, "def_fn_slot.zio", src).unwrap();
        assert_eq!(v.to_string(), "[5 12 30 7 15 5 120]");

        // Non-callable RHS must be rejected with a typed error (VM & AST).
        assert!(
            run_source(&c, "def_fn_bad_vm.zio", "(def #'not-a-fn 42)").is_err(),
            "VM must reject non-callable value in (def #'name expr)"
        );
        assert!(
            crate::bootstrap::eval_source(&c, "def_fn_bad_ast.zio", "(def #'not-a-fn 42)").is_err(),
            "AST must reject non-callable value in (def #'name expr)"
        );

        // %defun internal special form is retired.
        assert!(
            run_source(&c, "pct_defun_gone_vm.zio", "(%defun f (x) x)").is_err(),
            "VM must reject removed %defun"
        );
        assert!(
            crate::bootstrap::eval_source(&c, "pct_defun_gone_ast.zio", "(%defun f (x) x)")
                .is_err(),
            "AST must reject removed %defun"
        );
    }

    #[test]
    fn public_primitives_replace_removed_pct_forms() {
        let c = ctx();
        // Slice 2: call-with-values public builtin works on both AST and VM.
        let mv_prog = "(call-with-values (fn () (values 10 20 30)) (fn (a b c) (+ a b c)))";
        assert_eq!(
            run_source(&c, "cwv_vm.zio", mv_prog).expect("vm call-with-values"),
            Value::Integer(60)
        );
        assert_eq!(
            crate::bootstrap::eval_source(&c, "cwv_ast.zio", mv_prog)
                .expect("ast call-with-values"),
            Value::Integer(60)
        );
        // Slice 4: make-class / make-generic / add-method! / update-class! work directly.
        let zos_prog = r#"
            (make-class 'Box 'nil '((val :initarg :val :accessor box-val)))
            (def #'unbox (make-generic 'unbox '(b)))
            (add-method! #'unbox :primary '(Box) (fn (b) (box-val b)))
            (def b1 (make-instance Box :val 7))
            (update-class! 'Box 'nil '((val :initarg :val :accessor box-val) (tag :initform :v2 :accessor box-tag)) {:tag (fn (old) :v2)})
            [(unbox b1) (box-tag b1)]
        "#;
        let expected = "[7 :v2]";
        assert_eq!(
            format!(
                "{}",
                run_source(&c, "zos_prims_vm.zio", zos_prog).expect("vm zos prims")
            ),
            expected
        );
        let c2 = ctx();
        assert_eq!(
            format!(
                "{}",
                crate::bootstrap::eval_source(&c2, "zos_prims_ast.zio", zos_prog)
                    .expect("ast zos prims")
            ),
            expected
        );
        // Removed % forms are rejected on both faces.
        for bad in [
            "(%mv-call #'list (values 1 2))",
            "(%defclass Foo nil ())",
            "(%defgeneric g (x))",
            "(%defmethod g ((x Integer)) x)",
            "(%update-class Foo nil () {})",
        ] {
            assert!(
                run_source(&c, "pct_gone_vm.zio", bad).is_err(),
                "VM must reject removed form: {bad}"
            );
            assert!(
                crate::bootstrap::eval_source(&c, "pct_gone_ast.zio", bad).is_err(),
                "AST must reject removed form: {bad}"
            );
        }
    }
}

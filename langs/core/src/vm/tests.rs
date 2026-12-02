//! `crate::vm` behavioral tests (moved verbatim from the former
//! monolithic `bytecode.rs`).

use crate::context::EvalContext;
use crate::value::Value;

use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootstrap;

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
    fn defn_and_call() {
        let c = ctx();
        let v = run_source(&c, "t", "(defn sq [x] (* x x)) (sq 7)").unwrap();
        assert_eq!(v, Value::Integer(49));
    }

    #[test]
    fn closure_capture() {
        let c = ctx();
        let src = "
            (defn mk [k] (fn [x] (+ x k)))
            (def a (mk 10))
            (funcall a 5)
        ";
        let v = run_source(&c, "t", src).unwrap();
        assert_eq!(v, Value::Integer(15));
    }

    #[test]
    fn tail_recursive_loop() {
        let c = ctx();
        let src = "
            (defn loop1 [n] (if (= n 0) 42 (loop1 (- n 1))))
            (loop1 1000)
        ";
        let v = run_source(&c, "t", src).unwrap();
        assert_eq!(v, Value::Integer(42));
    }

    #[test]
    fn map_literal() {
        let c = ctx();
        let v = run_source(&c, "t", "(get {:a 1 :b 2} :a)").unwrap();
        assert_eq!(v, Value::Integer(1));
    }

    #[test]
    fn vector_literal() {
        let c = ctx();
        let v = run_source(&c, "t", "(get [10 20 30] 1)").unwrap();
        assert_eq!(v, Value::Integer(20));
    }

    #[test]
    fn compile_and_execute() {
        let c = ctx();
        let module = compile_source(&c, "t", "(defn id [x] x) (id 99)").unwrap();
        // The module value shape (Value::Map) round-trips through serialize.
        let s = serialize_module(&module).unwrap();
        let restored = deserialize_module(&s).unwrap();
        let _out = execute_module(&c, &restored).unwrap();
    }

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
        let res = run_source(&c, "t", "(loop [n 0] (if (= n 1000) n (recur (+ n 1))))");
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
        let v = run_source(&c, "t", "(defn id [x] x) (id 7)").unwrap();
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
            "(defn loop1 [n] (if (= n 0) 42 (loop1 (- n 1)))) (loop1 1000)",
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
}

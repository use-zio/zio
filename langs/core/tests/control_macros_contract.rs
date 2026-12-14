//! ADR-087 control-flow behavior at the language entry points.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_core::{bytecode, interpreter};

#[test]
fn catch_clauses_select_the_first_match_in_source_order() {
    let source = "[(try (/ 1 0)
                        (catch type-error :wrong-type)
                        (catch any :first-match)
                        (catch division-by-zero :later-match))
                   (try (/ 1 0)
                        (catch division-by-zero :first-match)
                        (catch any :later-match))]";
    let expected = Value::Vector(std::sync::Arc::new(im::vector![
        Value::Keyword("first-match".into()),
        Value::Keyword("first-match".into()),
    ]));
    type Eval = fn(&EvalContext, &str, &str) -> Result<Value, EvalError>;
    let executors: [(&str, Eval); 3] = [
        ("AST", bootstrap::eval_source),
        ("meta", interpreter::eval_source),
        ("VM", |ctx: &EvalContext, name: &str, src: &str| {
            bytecode::run_source(ctx, name, src)
        }),
    ];
    let actual: Vec<_> = executors
        .into_iter()
        .map(|(name, eval)| {
            let ctx = bootstrap::language_context(ModuleRoots::empty()).unwrap();
            let value = eval(&ctx, "catch-order.zio", source).unwrap();
            (name, value)
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            ("AST", expected.clone()),
            ("meta", expected.clone()),
            ("VM", expected)
        ]
    );
}

#[test]
fn a_clause_after_the_body_is_a_typed_error() {
    // `(try (danger) (catch ...) :tail)` used to compile with an EMPTY
    // handler table: the trailing form ended the clause run, so the catch
    // was reclassified as body data and the handler vanished. Both the
    // Rust face and the self-hosted compiler must refuse the shape.
    let source = "(try (error! 'X \"m\") (catch any e :caught) :tail)";
    type Eval = fn(&EvalContext, &str, &str) -> Result<Value, EvalError>;
    let executors: [(&str, Eval); 3] = [
        ("AST", bootstrap::eval_source),
        ("meta", interpreter::eval_source),
        ("VM", |ctx: &EvalContext, name: &str, src: &str| {
            bytecode::run_source(ctx, name, src)
        }),
    ];
    for (name, eval) in executors {
        let ctx = bootstrap::language_context(ModuleRoots::empty()).unwrap();
        let error = eval(&ctx, "clause-order.zio", source).expect_err(name);
        let text = format!("{error}");
        assert!(
            text.contains("try clauses must come after the body"),
            "{name}: {text}"
        );
    }
}

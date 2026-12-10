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

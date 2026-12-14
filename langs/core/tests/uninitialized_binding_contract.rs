//! ADR-062 runtime contract: missing, pending and initialized bindings are
//! distinct states on the AST, meta and instruction-VM faces.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::value::Value;

#[derive(Debug, Clone, Copy)]
enum Face {
    Ast,
    Meta,
    Vm,
}

const FACES: [Face; 3] = [Face::Ast, Face::Meta, Face::Vm];

fn context() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

fn run(face: Face, ctx: &EvalContext, source: &str) -> Result<Value, EvalError> {
    match face {
        Face::Ast => bootstrap::eval_source(ctx, "uninitialized.zio", source),
        Face::Meta => interpreter::eval_source(ctx, "uninitialized.zio", source),
        Face::Vm => bytecode::run_source(ctx, "uninitialized.zio", source),
    }
}

fn expect_uninitialized(result: Result<Value, EvalError>, name: &str) {
    match result.expect_err("the binding must not be read before initialization") {
        EvalError::UninitializedBinding {
            name: got,
            definition_site,
            span,
        } => {
            assert_eq!(got, name);
            assert!(
                definition_site.is_some(),
                "definition site must be retained"
            );
            assert!(span.span.is_some(), "read site must be retained");
        }
        other => panic!("expected UninitializedBinding, got {other:?}"),
    }
}

fn expect_symbol_not_found(result: Result<Value, EvalError>, name: &str) {
    match result.expect_err("the name must not be bound yet") {
        EvalError::SymbolNotFound(got, _) => assert_eq!(got, name),
        other => panic!("expected SymbolNotFound, got {other:?}"),
    }
}

fn assert_value(source: &str, expected: Value) {
    for face in FACES {
        let ctx = context();
        let value = run(face, &ctx, source)
            .unwrap_or_else(|error| panic!("{face:?}: {source} failed: {error}"));
        assert_eq!(value, expected, "{face:?}: {source}");
    }
}

#[test]
fn self_read_is_uninitialized_and_carries_both_locations() {
    for face in FACES {
        let ctx = context();
        expect_uninitialized(run(face, &ctx, "(def pending pending)"), "pending");
    }
}

#[test]
fn an_initializer_failure_leaves_the_binding_pending_until_redefined() {
    for face in FACES {
        let ctx = context();
        expect_uninitialized(run(face, &ctx, "(def pending pending)"), "pending");
        expect_uninitialized(run(face, &ctx, "pending"), "pending");
        assert_eq!(
            run(face, &ctx, "(def pending 7) pending").expect("redefinition completes"),
            Value::Integer(7),
            "{face:?}"
        );
    }
}

#[test]
fn uninitialized_binding_is_a_catchable_named_category() {
    assert_value(
        "(try (def pending pending)\n     (catch uninitialized-binding e (get e :type)))",
        Value::String("uninitialized-binding".into()),
    );
}

#[test]
fn parallel_let_initializers_still_read_the_outer_binding() {
    assert_value("(def x 7) (let ((x x)) x)", Value::Integer(7));
}

#[test]
fn function_bodies_can_reference_definitions_initialized_later() {
    assert_value(
        "(defun call-later () (later))\n(defun later () 42)\n(call-later)",
        Value::Integer(42),
    );
}

#[test]
fn a_pending_local_value_in_head_position_is_uninitialized_before_lisp2_rejection() {
    for face in FACES {
        let ctx = context();
        expect_uninitialized(run(face, &ctx, "(let () (f) (defun f () 1))"), "f");
    }
}

#[test]
fn defvar_does_not_evaluate_an_existing_initial_form() {
    assert_value(
        "(defvar value 5) (defvar value (error! 'should-not-run)) value",
        Value::Integer(5),
    );
}

#[test]
fn an_unbound_defvar_without_an_initializer_binds_nil() {
    assert_value("(defvar value) value", Value::Nil);
}

#[test]
fn defvar_initializer_reads_its_pending_binding() {
    for face in FACES {
        let ctx = context();
        expect_uninitialized(run(face, &ctx, "(defvar pending pending)"), "pending");
    }
}

#[test]
fn local_definition_initializer_does_not_fall_back_to_an_outer_value() {
    for face in FACES {
        let ctx = context();
        expect_uninitialized(run(face, &ctx, "(let ((x 1)) (let () (def x x)))"), "x");
    }
}

// ── The top level is a progressive environment, not a lexical scope ──
//
// ADR-062 决定 2：「定义顺序即初始化顺序」。顶层（全局环境）不是词法
// 作用域——它跨 REPL 单元与库装载渐进生长，因此一个名字在它的 `def`
// 执行之前根本不存在于环境里：读到它是**缺名**（SymbolNotFound），不是
// 「已声明未初始化」。词法作用域（fn/let/module 体）则相反：作用域
// 进入时已知其定义集合，故同名先被预留，读到它是 pending。
//
// 这条分界把 ADR-062 背景里「顶层前向引用」的读法定死：顶层前向引用
// 报缺名，作用域内前向引用报 UninitializedBinding。两者都是错误，但
// 诊断语义不同——顶层那个名字确实还不存在。

#[test]
fn a_top_level_forward_reference_is_a_missing_name() {
    for face in FACES {
        let ctx = context();
        expect_symbol_not_found(
            run(face, &ctx, "(def earlier later)\n(def later 1)"),
            "later",
        );
    }
}

#[test]
fn top_level_definitions_initialize_in_definition_order() {
    assert_value("(def first 1)\n(def second first)", Value::Integer(1));
}

#[test]
fn a_redefinition_initializer_reads_the_pending_binding_not_the_old_value() {
    for face in FACES {
        let ctx = context();
        expect_uninitialized(run(face, &ctx, "(def x 1)\n(def x x)"), "x");
    }
}

#[test]
fn a_scope_local_forward_reference_is_pending_not_missing() {
    for face in FACES {
        let ctx = context();
        expect_uninitialized(run(face, &ctx, "(let () (def a b) (def b 1))"), "b");
    }
}

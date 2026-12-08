//! ADR-083 module 合同（§8 合同清单八条 × 三执行面）。
//!
//! 内联 `(module …)` 在 AST（bootstrap::eval_source）、meta
//! （interpreter::eval_source）与 VM（bytecode::run_source，CLI 脚本
//! 生产路径）三面的可观察行为必须一致（裁决 1）；静默失效一律禁止
//! （裁决 2）。每条合同一个测试：同一源码在三面各跑一次，成功值逐面
//! 相等，失败信息逐面类型化。
//!
//! 1. 内联 module 两面等价（导出面一致 + 限定调用一致）
//! 2. 未支持的 module 形态报类型化错误（不得静默）
//! 3. 导出面并集语义（:export 子句 ∪ (export …)）
//! 4. 自有绑定校验（继承名导出 → 类型化错误）
//! 5. 未导出名不可见（含 :refer 显式点名）
//! 6. 同名重注册替换即刻可见；旧引用别名不自动跟随
//! 7. 脚本模式无宿主授权（config/argv 缺席）
//! 8. 包模块边界（包 intern 与模块装载互不代理）

use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::io::CapturingIoHost;
use zio_core::value::Value;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Face {
    Ast,
    Meta,
    Vm,
}

impl Face {
    const ALL: [Face; 3] = [Face::Ast, Face::Meta, Face::Vm];
    fn name(self) -> &'static str {
        match self {
            Face::Ast => "bootstrap",
            Face::Meta => "interpreter",
            Face::Vm => "bytecode",
        }
    }
}

/// ADR-087 D4.5 热重载边界: a production run refuses a same-name
/// module re-registration; a development run (the REPL's context)
/// allows it and keeps the replace-on-redefine semantics. The mode is
/// a property of the CONTEXT, never of the face — every face reads the
/// same gate.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Production,
    Development,
}

/// A context the way the CLI builds it: the production script
/// context, or the development REPL context (hot reload allowed).
fn context(mode: Mode) -> zio_core::context::EvalContext {
    let io = Arc::new(CapturingIoHost::new());
    // Inline-module contracts need no file roots; `load` cases live in
    // the conformance fixtures, not here.
    let ctx =
        bootstrap::language_context_with_io(ModuleRoots::empty(), io).expect("language context");
    if mode == Mode::Development {
        ctx.set_dev_module_reload(true);
    }
    ctx
}

/// Run one program on one face over one context.
fn run_on(
    ctx: &zio_core::context::EvalContext,
    face: Face,
    name: &str,
    src: &str,
) -> Result<Value, EvalError> {
    match face {
        Face::Ast => bootstrap::eval_source(ctx, name, src),
        Face::Meta => interpreter::eval_source(ctx, name, src),
        Face::Vm => bytecode::run_source(ctx, name, src),
    }
}

/// Run one program on one face over a fresh production context.
fn run(face: Face, name: &str, src: &str) -> Result<Value, EvalError> {
    let ctx = context(Mode::Production);
    run_on(&ctx, face, name, src)
}

/// Run one program on all three faces: every face must succeed and every
/// face must observe the SAME value (裁决 1 两面等价的强形式).
fn same_value_on_all_faces(name: &str, src: &str) -> Value {
    let mut observed: Option<(Face, Value)> = None;
    for face in Face::ALL {
        let value = run(face, name, src)
            .unwrap_or_else(|e| panic!("{name} failed on {}: {e}", face.name()));
        match &observed {
            None => observed = Some((face, value)),
            Some((first_face, first)) => {
                assert_eq!(
                    first,
                    &value,
                    "{name}: face {} and {} disagree (ADR-083 裁决 1)",
                    first_face.name(),
                    face.name()
                );
            }
        }
    }
    observed.expect("three faces were run").1
}

/// Run one program on all three faces: every face must fail with a typed
/// error mentioning `needle` (裁决 2 静默失效禁止).
fn typed_error_on_all_faces(name: &str, src: &str, needle: &str) {
    for face in Face::ALL {
        let err = run(face, name, src)
            .map(|v| panic!("{name} succeeded on {} with {v}", face.name()))
            .expect_err("expected a typed error");
        assert!(
            err.to_string().contains(needle),
            "{name} on {}: error text missing {needle:?}: {err}",
            face.name()
        );
    }
}

/// 合同 1：内联 module 在三面的导出面与限定调用一致（含 module-exports
/// 查询与限定名调用两个可观察点，ADR-083 裁决 7 的双面用例形态）。
#[test]
fn inline_module_surface_and_qualified_call_agree_across_faces() {
    let value = same_value_on_all_faces(
        "c1",
        r#"(module :c1.m :export [sq] (defun sq [x] (* x x)))
[(c1.m/sq 6)
 (count (get (module-exports :c1.m) :exports))
 (map (fn [b] (get b :name)) (get (module-exports :c1.m) :exports))]"#,
    );
    match &value {
        Value::Vector(items) => {
            assert_eq!(items.len(), 3);
            assert_eq!(items[0], Value::Integer(36), "qualified call: {value}");
            assert_eq!(items[1], Value::Integer(1), "export surface size: {value}");
        }
        other => panic!("expected a vector of observables, got {other}"),
    }
}

/// 合同 2：未支持的 module 形态一律类型化错误，绝不静默——名字类型、
/// :export 载体类型、导出名不是自有绑定，三面各自报错。
#[test]
fn unsupported_module_forms_are_typed_never_silent() {
    typed_error_on_all_faces("c2-name", "(module 42 (def x 1))", "module name");
    typed_error_on_all_faces(
        "c2-export-carrier",
        "(module :c2.m :export 5 (def x 1))",
        "must be a list or vector",
    );
    typed_error_on_all_faces(
        "c2-not-owned",
        "(module :c2.m :export [nope] (def x 1))",
        "module c2.m export nope is not an owned binding",
    );
}

/// 合同 3：导出面 = :export 子句 ∪ body 内 (export …) 收集的并集，
/// 重复声明去重；并集内的名字 :refer 可见。
#[test]
fn export_surface_is_the_union_of_clause_and_call() {
    let value = same_value_on_all_faces(
        "c3",
        r#"(module :c3.m :export [a] (def a 1) (def b 2) (export b))
(require :c3.m :refer [a b])
(module :c3.d :export [a] (def a 1) (export a))
[(+ a b)
 (count (get (module-exports :c3.m) :exports))
 (count (get (module-exports :c3.d) :exports))]"#,
    );
    match &value {
        Value::Vector(items) => {
            assert_eq!(items[0], Value::Integer(3), "union members referable");
            assert_eq!(items[1], Value::Integer(2), "clause ∪ call: {value}");
            assert_eq!(items[2], Value::Integer(1), "duplicates deduped: {value}");
        }
        other => panic!("expected a vector of observables, got {other}"),
    }
}

/// 合同 4：导出名必须自有绑定——继承名不可导出，三面同报类型化错误
/// `module {name} export {sym} is not an owned binding`。
#[test]
fn exports_must_be_owned_bindings() {
    typed_error_on_all_faces(
        "c4",
        r#"(def inherited 5)
(module :c4.m :export [inherited] (def own 1))"#,
        "module c4.m export inherited is not an owned binding",
    );
}

/// 合同 5：未导出名从模块外不可见——:refer 显式点名是类型化错误，
/// 限定名访问回落到普通 symbol not found。
#[test]
fn unexported_names_are_invisible_including_explicit_refer() {
    typed_error_on_all_faces(
        "c5-refer",
        r#"(module :c5.m (def hidden 1) (def shown 2) (export shown))
(require :c5.m :refer [hidden])"#,
        "module c5.m does not export owned binding hidden",
    );
    typed_error_on_all_faces(
        "c5-qualified",
        r#"(module :c5.m (def hidden 1) (def shown 2) (export shown))
(require :c5.m)
c5.m/hidden"#,
        "symbol not found",
    );
}

/// 合同 6：同名重注册替换旧模块且即刻可见（限定名读新值）；已装进
/// 环境的旧引用别名（:as map）不自动跟随，仍是注册时快照。
///
/// ADR-087 D4.5 把重注册收窄为开发期能力：正式运行拒绝同名重注册
/// （负例在本文件另立），替换语义只在开发运行（REPL 的上下文）里
/// 成立。所以这条正例跑在真正的开发上下文里——上下文开启热重载，
/// 三面各自在自己的开发上下文上读同一份结果。
#[test]
fn re_registration_replaces_immediately_and_aliases_do_not_follow() {
    let src = r#"(module :c6.m :export [v] (def v 1))
(require :c6.m :as al)
(def stale (get al :v))
(module :c6.m :export [v] (def v 2))
[stale (get al :v) c6.m/v]"#;
    let mut observed: Option<(Face, Value)> = None;
    for face in Face::ALL {
        let ctx = context(Mode::Development);
        let value = run_on(&ctx, face, "c6", src)
            .unwrap_or_else(|e| panic!("c6 failed on {}: {e}", face.name()));
        match &observed {
            None => observed = Some((face, value)),
            Some((first_face, first)) => {
                assert_eq!(
                    first,
                    &value,
                    "c6: face {} and {} disagree (ADR-083 裁决 1)",
                    first_face.name(),
                    face.name()
                );
            }
        }
    }
    let value = observed.expect("three faces were run").1;
    match &value {
        Value::Vector(items) => {
            assert_eq!(items[0], Value::Integer(1), "alias was a snapshot");
            assert_eq!(
                items[1],
                Value::Integer(1),
                "old alias does not auto-follow the replacement: {value}"
            );
            assert_eq!(
                items[2],
                Value::Integer(2),
                "qualified access reads the replacement immediately: {value}"
            );
        }
        other => panic!("expected a vector of observables, got {other}"),
    }
}

/// 合同 6 的负例（ADR-087 D4.5）：正式运行拒绝同名重注册，且拒绝
/// 落在新体求值之前——被拒的定义从未存在，第一个注册仍供旧值。
#[test]
fn production_run_refuses_same_name_re_registration() {
    for face in Face::ALL {
        let ctx = context(Mode::Production);
        run_on(
            &ctx,
            face,
            "c6-prod-first",
            "(module :c6p.m :export [v] (def v 1))",
        )
        .unwrap_or_else(|e| panic!("first definition failed on {}: {e}", face.name()));
        let err = run_on(
            &ctx,
            face,
            "c6-prod-second",
            "(module :c6p.m :export [v] (def v 2) (def leaked 9))",
        )
        .expect_err("a production run must refuse a same-name re-registration");
        let text = err.to_string();
        assert!(
            text.contains("module-redefine") && text.contains("already registered"),
            "{}: typed refusal, got: {text}",
            face.name()
        );
        // The refused body never ran: its definition does not exist, and
        // the first registration still serves its original value.
        let err = run_on(&ctx, face, "c6-prod-leak", "c6p.m/leaked")
            .expect_err("the refused body must leave no definition behind");
        assert!(
            err.to_string().contains("not found"),
            "{}: no leaked definition, got: {err}",
            face.name()
        );
        let value = run_on(&ctx, face, "c6-prod-value", "c6p.m/v")
            .unwrap_or_else(|e| panic!("first registration must still serve: {e}"));
        assert_eq!(value, Value::Integer(1), "{}: first value", face.name());
    }
}

/// 合同 7：脚本模式默认无宿主授权——config/argv 缺席，读它们是
/// symbol not found，而不是某种默认读法。
#[test]
fn script_mode_has_no_host_grants() {
    typed_error_on_all_faces("c7-config", "(config :argv)", "symbol not found: config");
    typed_error_on_all_faces("c7-argv", "argv", "symbol not found: argv");
}

/// 合同 8：包管符号身份，模块管代码装载，互不代理——模块不是包，
/// 包不是模块，各自的名字与查询面互不可见。
#[test]
fn package_and_module_do_not_proxy_each_other() {
    let value = same_value_on_all_faces(
        "c8",
        r#"(module :c8.m :export [v] (def v 11))
(defpackage :c8.p :export [w])
[(find-package :c8.m)
 (package? (find-package :c8.p))
 (get (module-exports :c8.p) :status)
 (count (get (module-exports :c8.m) :exports))
 (do (intern (find-package :c8.p) 'w) (package-lookup (find-package :c8.p) 'w))]"#,
    );
    match &value {
        Value::Vector(items) => {
            assert_eq!(items[0], Value::Nil, "a module is not a package: {value}");
            assert_eq!(items[1], Value::Boolean(true), "the package is a package");
            assert_eq!(
                items[2],
                Value::Keyword("not-loaded".into()),
                "a package is not a module: {value}"
            );
            assert_eq!(items[3], Value::Integer(1), "the module is a module");
            assert_eq!(
                items[4],
                Value::Keyword("external".into()),
                "package interns and exports on its own terms"
            );
        }
        other => panic!("expected a vector of observables, got {other}"),
    }
}

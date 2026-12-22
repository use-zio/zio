//! ADR-087 §3 Shape 兼容层合同：`(shape cl)` → `std/shape/cl`。
//!
//! Pin 住的验收面：
//! ① 两模块同进程，仅声明 Shape 的模块见其宏——Shape 的运行期绑定是本
//!    模块自己的导入（install_require_spec → 模块 env 双槽），绝不进全
//!    局：Shape 模块装载之后，未声明 Shape 的模块仍然看不到 dolist；
//! ② 显式 `:refer` 优先于 Shape 导出——编译面经 zc-module 的 claimed
//!    名过滤（宏展开用被引模块的宏），运行面经 finish_shape 的 exclude
//!    （不产生 import conflict）；
//! ③ Shape 不改严格 Lisp-2：方言宏在头位照常展开，而局部值绑定作调用
//!    头仍是 ADR-087 D1 类型化拒绝，`call` 才能调值槽函数；
//! ④ `clj` / `scheme` 是 ADR-087 开放项——具名拒绝，绝不假成功。
//!
//! 面：AST（bootstrap::eval_source）与 VM（bytecode::compile_source +
//! execute_module）。VM 面的宏只能在编译期展开，Shape 宏值经
//! `compiler/shape-macros` 原语进编译态——这正是本合同要钉住的核心接
//! 缝。元面不载 v1 模块头，不在本合同范围。
//!
//! 探针形状：每个用例的模块体最后一个表单就是结果（模块形式的返回
//! 值），探针不依赖脚本侧的限定名解析。

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

const SHAPE_CL_SOURCE: &str = include_str!("../../../libs/std/src/shape/cl.zio");

/// 显式 :refer 的优先级对照物：与 Shape 同名（prog1）的方言宏，展开为
/// 自求值的关键字——两面上「展开结果」都是可观察值，命中即证明被引
/// 模块的宏赢了。
const ALT_SOURCE: &str = r#"(module std/test/alt (export [prog1]))
(defmacro prog1 (&rest forms) (list 'quote :alt-prog1))
"#;

/// 非宏对照物：与 Shape 同名（prog1）的普通 fn，返回首参——显式导入的
/// 非宏落地名同样认领 Shape（运行面 fallback 按名跳过、编译面按落地名
/// 阻断 Shape 供给），头位照 Lisp-2 解析函数槽。
const PLAINFN_SOURCE: &str = r#"(module std/test/plainfn (export [prog1]))
(defun prog1 (a b) a)
"#;
/// 第一个 spec 的对照物：与 prog1 无关的最小模块——`:refer []` 空认领
/// 不落地任何名，第二个 spec 的显式认领照常结算。
const ABSENT_SOURCE: &str = r#"(module std/test/absent (export [nowhere]))
(defun nowhere () :nowhere)
"#;

fn context() -> (EvalContext, Arc<BufferIoHost>) {
    let io = Arc::new(BufferIoHost::with_files(vec![
        (
            "/contracts/std/src/shape/cl.zio".into(),
            SHAPE_CL_SOURCE.into(),
        ),
        ("/contracts/std/test/alt.zio".into(), ALT_SOURCE.into()),
        (
            "/contracts/std/test/plainfn.zio".into(),
            PLAINFN_SOURCE.into(),
        ),
        (
            "/contracts/std/test/absent.zio".into(),
            ABSENT_SOURCE.into(),
        ),
    ]));
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    (ctx, io)
}

/// AST 面求值一个表达式字面量（期望值的基准面；Value 相等是结构相
/// 等，与两面的 Display 无关）。
fn literal(expr: &str) -> Value {
    let (ctx, _io) = context();
    bootstrap::eval_source(&ctx, "expected-literal", expr)
        .unwrap_or_else(|e| panic!("literal {expr}: {e}"))
}

fn eval_faces(source: &str) -> Vec<Result<Value, EvalError>> {
    vec![
        // face 1: tree-walk evaluator — the module form and its body
        // run in one source; macros expand at eval time out of the
        // module env the shape require filled.
        {
            let (ctx, _io) = context();
            bootstrap::eval_source(&ctx, "shape-ast", source)
        },
        // face 2: compiled frontend + VM — the module body compiles
        // inside the module form, so the shape macros must already be
        // in the compile-time table (compiler/shape-macros) when the
        // body expands.
        //
        // Each face gets its own context: a face is an independent
        // runtime, and the ADR-087 D4.5 re-registration gate refuses a
        // same-name module twice in one run — sharing one context made
        // face 1's module instruction a re-registration of face 0's.
        {
            let (ctx, _io) = context();
            bytecode::compile_source(&ctx, "shape-vm", source)
                .and_then(|m| bytecode::execute_module(&ctx, &m))
        },
    ]
}

fn assert_faces_value(source: &str, expected: Value) {
    for (face, result) in eval_faces(source).into_iter().enumerate() {
        let value = result.unwrap_or_else(|e| panic!("face {face}: probe failed: {e}"));
        assert_eq!(value, expected, "face {face}: {source}");
    }
}

fn assert_faces_error(source: &str, needle: &str) {
    for (face, result) in eval_faces(source).into_iter().enumerate() {
        let error = result.expect_err(&format!("face {face}: should fail: {source}"));
        assert!(
            error.to_string().contains(needle),
            "face {face}: {error} (missing \"{needle}\")"
        );
    }
}

/// The declared Shape supplies all four macros with the same behavior on both faces.
#[test]
fn shape_module_expands_the_dialect_macros() {
    let source = r#"(module zio/demo (edition 1) (shape cl))
  (def hits [])
  (def walked
    (dolist [x (list 1 nil 3)] (set! hits (conj hits x))))
  (def first-value (prog1 (do (set! hits (conj hits :first)) 1)
                          (set! hits (conj hits :after-first))))
  (def second-value (prog2 (set! hits (conj hits :before-second))
                           (do (set! hits (conj hits :second)) 2)
                           (set! hits (conj hits :after-second))))
  [walked hits first-value second-value
   (ignore-errors (error "boom"))
   (ignore-errors (nth [1 2] 99))
   (ignore-errors 1 2)]
"#;
    assert_faces_value(
        source,
        literal(
            "[nil [1 nil 3 :first :after-first :before-second :second :after-second] 1 2 nil nil 2]",
        ),
    );
}

#[test]
fn shape_dolist_rejects_malformed_bindings() {
    assert_faces_error(
        "(module zio/demo (edition 1) (shape cl))\n(dolist [x] 1)",
        "no matching defsyntax clause",
    );
}

/// ① 隔离：同一进程先定义声明 Shape 的模块，随后的未声明模块体里仍
/// 看不到方言宏——Shape 绑定是模块导入，不是全局写入。
#[test]
fn module_without_the_shape_cannot_see_the_shape_macros() {
    let shaped = r#"(module zio/shaped (edition 1) (shape cl))
  (defun w () (prog1 :first :second))
  (w)
"#;
    let plain = r#"(module zio/plain (edition 1))
  (defun w () (prog1 :first :second))
  (w)
"#;
    for (face, result) in eval_faces(shaped).into_iter().enumerate() {
        result.unwrap_or_else(|e| panic!("face {face}: shaped module failed: {e}"));
    }
    assert_faces_error(plain, "prog1");
}
/// ②（前置守卫）alt 的 prog1 只经模块头进入目标模块：根 env 从未定义
/// 或导入该名——裸头位 `(prog1 ...)` 在无任何 require 的脚本里必须报
/// 错，防止「根环境碰巧已有宏」造成的假绿。
#[test]
fn the_root_env_never_defines_the_alt_macro() {
    let (ctx, _io) = context();
    let error = bootstrap::eval_source(&ctx, "no-root-prog1", "(prog1 :a :b)")
        .expect_err("prog1 must be absent from the root env");
    assert!(
        error.to_string().contains("prog1"),
        "{error} (missing \"prog1\")"
    );
}

/// ② 显式 `:refer` 优先于 Shape 导出：zio/mixed 声明 Shape 又显式引
/// std/test/alt 的 prog1，头位展开命中 alt 的宏（:alt-prog1），既不产
/// 生 import conflict，也不让 Shape 的 prog1 赢。alt 只经模块头 require
/// 进入本模块——根 env 从未见过 prog1（前置守卫见上一用例）。
#[test]
fn explicit_refer_wins_over_the_shape_surface() {
    let source = r#"(module zio/mixed (edition 1) (shape cl) (require [std/test/alt :refer [prog1]]))
  (defun pick () (prog1 :a :b))
  (pick)
"#;
    assert_faces_value(source, literal(":alt-prog1"));
}

/// ② 对照（Main 裁定）：`:refer :all` 加显式 `:exclude [prog1]` 时，
/// 被排除名不算显式认领——Shape 供给回退生效，头位展开命中 Shape 的
/// prog1（:first），而非 alt 的。
#[test]
fn excluded_refer_names_fall_back_to_the_shape() {
    let source = r#"(module zio/minus (edition 1) (shape cl) (require [std/test/alt :refer :all :exclude [prog1]]))
  (defun pick () (prog1 :first :second))
  (pick)
"#;
    assert_faces_value(source, literal(":first"));
}
/// ②（直列多 spec）D4.3 直列 spec 的认领按逐个 spec 结算：同一条
/// `(require …)` 子句的第二项 spec 显式 `:refer [prog1]` 也实际落地，
/// 头位展开命中 alt 的宏（:alt-prog1），Shape 供给让位——不是只有首项
/// spec 参与认领（zc-shape-claimed 旧读法把首个 spec 当旧外层列表，
/// 第二项的认领全部丢失）。
#[test]
fn second_spec_in_one_require_clause_claims_against_the_shape() {
    let source = r#"(module zio/two-specs (edition 1) (shape cl) (require [std/test/absent :refer []] [std/test/alt :refer [prog1]]))
  (defun pick () (prog1 :a :b))
  (pick)
"#;
    assert_faces_value(source, literal(":alt-prog1"));
}

/// ①（反向）未声明 Shape 的模块先出现也照旧拒绝——隔离与装载顺序无
/// 关，来自「Shape 只进声明它的模块 env」这一件事本身。
/// ②（非宏认领）显式导入的非宏 prog1（普通 fn）同样赢过 Shape 供给：
/// 运行面 fallback 按落地名跳过（不产生 import conflict），编译面按落
/// 地名阻断 Shape 宏展开，头位照 Lisp-2 解析函数槽的 fn——两面一致返
/// 回首参，绝不是 Shape 宏的 :first。
#[test]
fn explicit_non_macro_import_claims_against_the_shape() {
    let source = r#"(module zio/plainwin (edition 1) (shape cl) (require [std/test/plainfn :refer [prog1]]))
  (defun pick () (prog1 :a :b))
  (pick)
"#;
    assert_faces_value(source, literal(":a"));
}

#[test]
fn isolation_holds_regardless_of_load_order() {
    let plain = r#"(module zio/plain (edition 1))
  (defun w () (dolist [x [1 2 3]] x) :plain)
  (w)
"#;
    let shaped = r#"(module zio/shaped (edition 1) (shape cl))
  (defun w () (dolist [x [1 2 3]] x) :shaped)
  (w)
"#;
    assert_faces_error(plain, "dolist");
    assert_faces_value(shaped, literal(":shaped"));
}

/// ③ Shape 不改严格 Lisp-2：Shape 模块体里值槽函数仍必须经 `call`
/// 调用，裸头位是 ADR-087 D1 的类型化拒绝——Shape 的宏出现在头位不改
/// 变这条规则。
#[test]
fn shape_keeps_strict_lisp2_call_heads() {
    let ok = r#"(module zio/l2 (edition 1) (shape cl))
  (let ((adder (fn (x) (+ x 1))))
    (call adder 1))
"#;
    assert_faces_value(ok, literal("2"));
    let bare = r#"(module zio/l2 (edition 1) (shape cl))
  (let ((adder (fn (x) (+ x 1))))
    (adder 1))
"#;
    assert_faces_error(bare, "call adder");
}

/// ④ `clj` / `scheme` 是 ADR-087 开放项：具名拒绝，不假成功——AST 面
/// 在模块形式求值处报，VM 面在模块指令执行处报，两面同串。
#[test]
fn unenabled_shapes_are_rejected_by_name() {
    for shape in ["clj", "unknown-shape"] {
        let source = format!("(module zio/bad (edition 1) (shape {shape}))\n");
        for (face, result) in eval_faces(&source).into_iter().enumerate() {
            let error = result.expect_err(&format!("face {face}: shape {shape} must be refused"));
            let message = error.to_string();
            assert!(
                message.contains(shape) && message.contains("not enabled"),
                "face {face}: shape {shape}: {message}"
            );
        }
    }
}

/// Scripts can also import the Shape as a standard module. The VM executes
/// the require before compiling the unit that uses the macro.
#[test]
fn explicit_require_of_the_shape_module_still_works() {
    let (ctx, _io) = context();
    let ast = bootstrap::eval_source(
        &ctx,
        "shape-req-ast",
        "(require [std/shape/cl :refer [prog1]])\n(prog1 :first :second)",
    )
    .unwrap_or_else(|e| panic!("ast face: {e}"));
    assert_eq!(ast, literal(":first"));

    bytecode::compile_source(
        &ctx,
        "shape-req-vm",
        "(require [std/shape/cl :refer [prog1]])",
    )
    .and_then(|m| bytecode::execute_module(&ctx, &m))
    .unwrap_or_else(|e| panic!("vm require: {e}"));
    let probe = bytecode::compile_source(&ctx, "shape-req-probe", "(prog1 :first :second)")
        .and_then(|m| bytecode::execute_module(&ctx, &m))
        .unwrap_or_else(|e| panic!("vm probe: {e}"));
    assert_eq!(probe, literal(":first"));
}

/// 定义处宏卫生（MacroDefsiteRepair 段的 Shape 侧断言）：Shape 模块
/// own 的私有辅助 cl--bound?（dolist 循环条件经它生成，不导出）在展
/// 开中按定义处解析——消费者模块的 flet 同名绑定不得捕获。若被捕获
/// （循环条件恒假），dolist 零步走、log 为空；定义处解析正确则逐元
/// 素走满 [1 2 3]。core 世界名（count/nth/<）按冻结读法保持调用点解
/// 析，不在本用例范围（MacroDefsiteRepair 待 Main 裁决项）。
#[test]
fn consumer_flet_binding_must_not_capture_shape_macro_free_refs() {
    let source = r#"(module zio/hyg (edition 1) (shape cl))
  (def log [])
  (defun probe ()
    (flet [(cl--bound? (i c) false)]
      (dolist [x [1 2 3]] (set! log (conj log x))))
    log)
  (probe)
"#;
    assert_faces_value(source, literal("[1 2 3]"));
}

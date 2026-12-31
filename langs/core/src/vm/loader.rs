//! Source loading entry points (ADR-021): the compiled default path.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::context::{EvalContext, EvalEngine, EvalRuntime};
use crate::error::EvalError;
use crate::sexp::Sexp;
use crate::value::{NativeFn, NativeMetadata, Value};

// ─── compiler/* mechanism metadata (L7) ─────────────────────────────────
// 自举编译器（compiler.zio）依赖的宿主钩子。内部面 API：句柄与协议形状
// 由编译器前端约定，用户代码一般不应直接调用。

const fn cmeta(params: &'static [&'static str], doc: &'static str) -> NativeMetadata {
    NativeMetadata {
        params,
        rest: None,
        doc,
        category: "internal",
    }
}

const COMPILER_NAME_META: NativeMetadata = cmeta(
    &["node"],
    "compiler/name (node) — 取语法节点的符号/关键字文本；其他值返回其 repr。编译器展开用。",
);
const COMPILER_POSITION_META: NativeMetadata = cmeta(
    &["node"],
    "compiler/position (node) — 取语法节点跨度 [line col]，无跨度返回 Nil。",
);
const COMPILER_FORM_META: NativeMetadata = cmeta(
    &["node"],
    "compiler/form (node) — 语法节点 → 纯数据（list/vector/map）；非节点原样返回。",
);
const COMPILER_DATUM_META: NativeMetadata = cmeta(
    &["value"],
    "compiler/datum (value) — 递归剥离语法节点元数据为纯 datum（list/vector/map 深处理）。",
);
const COMPILER_ORDER_KEYS_META: NativeMetadata = cmeta(
    &["m"],
    "compiler/order-keys (m) — map 键按规范化稳定序排序返回向量（含类型标签）；编译期代码生成的确定性依赖它。",
);
const COMPILER_SLOT_TYPE_PREDICATES_META: NativeMetadata = cmeta(
    &["slots"],
    "compiler/slot-type-predicates (slots) — ADR-093 L1 编译期接缝：沿 slot_type 的位置感知遍历从槽定义 datum 中按遍历序抽取每个 :type 的 Where 谓词形式（仅谓词位置：Where 第 2 位、MapShape 值、Fn &key 二元组第二项；OneOf 字面量与 effects 子句永不进入），返回谓词形式向量。编译器把它们各编译为定义作用域下的零参工厂，类指令在捕获点逐个调用以物化谓词——谓词本身从不在定义期执行。",
);
const COMPILER_FLOAT_BITS_META: NativeMetadata = cmeta(
    &["number"],
    "compiler/float-bits (number) — 返回 IEEE-754 位型（整数先转 f64）。跨端浮点一致性用。",
);
const COMPILER_FAIL_META: NativeMetadata = cmeta(
    &["name", "position", "kind", "message"],
    "compiler/fail (name position kind message) — 抛编译期错误：kind ∈ recur-not-tail/recur-without-loop/invalid-form/invalid-handle-clause/duplicate-effect-clause/invalid-handle-option/unsupported-handle-option/invalid-effect-parameters/invalid-declare-clause/declare-conflict/open-effect-call/undeclared-export/type-mismatch；position [line col] 回查源码 span。",
);
const COMPILER_INSTALL_RULES_META: NativeMetadata = cmeta(
    &["name", "body"],
    "compiler/install-rules (name body) — 把 body 安装为符号 name 的宏规则进根 env（自举编译器安装钩子）。",
);
const COMPILER_INSTALL_MACRO_META: NativeMetadata = cmeta(
    &["name", "artifact"],
    "compiler/install-macro (name artifact) — 安装编译好的宏模块 artifact 为宏函数；缺源码时补编译来源。",
);
const COMPILER_ATTACHED_DOC_META: NativeMetadata = cmeta(
    &["node", "module?"],
    "compiler/attached-doc (node module?) — 按 ADR-080 注释归附合同读取语法节点附带的文档载荷（{:text :format} 或 nil）。",
);
const COMPILER_SYNTAX_FRAME_BEGIN_META: NativeMetadata = cmeta(
    &[],
    "compiler/syntax-frame-begin () — 打开一个词法语法帧（ADR-089 轨道A / ADR-090 §2.1）：with-syntax 编译期装配的内部钩子，帧只存在于被装配 body 的编译期。",
);
const COMPILER_SYNTAX_FRAME_END_META: NativeMetadata = cmeta(
    &[],
    "compiler/syntax-frame-end () — 关闭最内层语法帧；离块即还原，无全局写入。",
);
const COMPILER_INSTALL_TAG_HANDLER_META: NativeMetadata = cmeta(
    &["tag", "artifact"],
    "compiler/install-tag-handler (tag artifact) — 把编译好的 tag handler 函数装入当前语法帧；handler 不进任何 env 槽，仅帧内可达。",
);
const COMPILER_EXPAND_TAG_META: NativeMetadata = cmeta(
    &["parts", "call-node"],
    "compiler/expand-tag (parts call-node) — 原始外语块的编译期接缝：沿语法帧解析 tag handler，以块自身 (tag params body) 数据在编译期调用，返回展开式；未装配即 tag-not-assembled 类型化错误并指向块 span。",
);
const COMPILER_ASSEMBLY_LANE_META: NativeMetadata = cmeta(
    &["declaration", "key", "index"],
    "compiler/assembly-lane (declaration key index) — ADR-089 §2.3 装配通道读取接缝：with-assembly 展开的受信 lane 调用本体。declaration 是预检返回的已验证声明对象（绝不按名重读，避免帧内混代）；key ∈ :layers/:handlers；index 为 nil 返回整个通道向量、为整数返回该下标元素。调用头经 base env 私有 defsite lane 的固定 marker 槽路由，用户拼写不可达。机制初始化时注册一次（见 register）。",
);
const COMPILER_ASSEMBLY_VIEW_META: NativeMetadata = cmeta(
    &["value", "name"],
    "compiler/assembly-view (value name) — ADR-089 §2.3 编译面声明读取接缝：把 defassembly 声明对象解成编译面数据视图（:syntax/:tags/:layers/:handlers 四通道与 :decl/:source 版本对）；非声明对象按装配名类型化拒绝。仅编译面可达。",
);
const COMPILER_SHAPE_MACROS_META: NativeMetadata = cmeta(
    &["shape"],
    "compiler/shape-macros (shape) — ADR-087 §3 Shape 编译期接缝：经模块装载器装载 zio/shape/<shape>（共享 ModuleTable 缓存），只读其导出表里的宏值，返回 [name macro-value] 对的向量；不写任何 env、不进全局。v1 仅 :cl。",
);
const COMPILER_MACRO_VALUE_META: NativeMetadata = cmeta(
    &["name", "artifact"],
    "compiler/macro-value (name artifact) — 把编译好的宏模块 artifact 构建成 Macro 值但不安装（ADR-087 §3 编译期接缝）：模块体编译把它放进编译态宏表，运行期 [:macro] 指令负责模块 env 安装。",
);
const COMPILER_RULES_VALUE_META: NativeMetadata = cmeta(
    &["name", "rules"],
    "compiler/rules-value (name rules) — 把 defsyntax 规则构建成 Macro 值但不安装（ADR-087 §3 编译期接缝）：模块体编译态专用，运行期 [:macro-rules] 指令负责模块 env 安装。",
);
const COMPILER_IMPORT_MACROS_META: NativeMetadata = cmeta(
    &["clause"],
    "compiler/import-macros (clause) — ADR-087 D4.3 编译期导入接缝：一条头 require/reexport 子句 datum 进，其 spec 实际落地的 [落地名 宏值] 对向量出。选择与运行期 install_require_spec 同一条 loader/select 接缝（parse_require_spec + ensure_module_loaded，共享 ModuleTable 缓存；:refer/:refer :all 扣 :exclude、:rename 应用到落地名）。只读：不写任何 env 或 scope，运行期 require 仍是冲突与非宏导出的权威。",
);
const COMPILER_DEFAULT_TYPECHECK_MODE_META: NativeMetadata = cmeta(
    &[],
    "compiler/default-typecheck-mode () — 读取宿主配置的默认静态检查模式（:off/:warn/:strict 或 nil），用于模块未显式声明 typecheck 时的默认回退（ADR-012）。",
);
const COMPILER_WARN_META: NativeMetadata = cmeta(
    &["message"],
    "compiler/warn (message) — 发出编译期非致命告警至宿主的诊断通道或 stderr，绝不污染标准输出（ADR-012/ADR-013）。",
);
use super::*;
use crate::gc::Gc;

// ─── Bootstrap entry points ─────────────────────────────────────────────

/// Native host hooks the Zio compiler expects. Every name here is referenced
/// from `langs/core/assets/compiler/compiler.zio`. Names are kept under the `compiler/`
/// namespace to match the source.
pub fn register(ctx: &EvalContext) {
    // Mechanism natives live in the shared base env (WP-02): the compiled
    // frontend resolves them through its lexical chain
    // (compiler_env → base), so a user definition of the same name in the
    // root env cannot shadow them. The install hooks still capture the
    // root `env` — that is where user macros and rules must land so the
    // frontend's macro expansion (`interpreter/env :lookup 0`) sees them.
    // The context itself is not cloneable (the RefCells inside it would
    // alias), so only the `Gc<Env>` handles are captured, letting the
    // NativeFn closures outlive the `register` frame as `static`.
    let _env = ctx.env.clone();
    let base = crate::bootstrap::base_env(ctx);
    let register_into: &Gc<crate::env::Env> = &base;
    register_into.set_fn(
        "compiler/name".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/name", move |args, _| {
                Ok(Value::String((compiler_name(args)?).into()))
            })
            .with_metadata(&COMPILER_NAME_META),
        )),
    );
    register_into.set_fn(
        "compiler/position".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/position", move |args, _| compiler_position(args))
                .with_metadata(&COMPILER_POSITION_META),
        )),
    );
    register_into.set_fn(
        "compiler/form".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/form", |args, _| {
                compiler_form(compiler_argument(&args)?)
            })
            .with_metadata(&COMPILER_FORM_META),
        )),
    );
    register_into.set_fn(
        "compiler/datum".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/datum", |args, _| {
                compiler_datum(compiler_argument(&args)?)
            })
            .with_metadata(&COMPILER_DATUM_META),
        )),
    );
    register_into.set_fn(
        "compiler/order-keys".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/order-keys", move |args, _| {
                compiler_order_keys(args)
            })
            .with_metadata(&COMPILER_ORDER_KEYS_META),
        )),
    );
    register_into.set_fn(
        "compiler/slot-type-predicates".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/slot-type-predicates", move |args, _| {
                let one = args
                    .first()
                    .ok_or_else(|| EvalError::wrong_arg_count(1, 0))?;
                Ok(Value::Vector(Arc::new(
                    crate::zos::slot_type::extract_predicates(one)
                        .into_iter()
                        .collect(),
                )))
            })
            .with_metadata(&COMPILER_SLOT_TYPE_PREDICATES_META),
        )),
    );
    register_into.set_fn(
        "compiler/float-bits".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/float-bits", move |args, _| {
                Ok(Value::Integer(compiler_float_bits(args)?))
            })
            .with_metadata(&COMPILER_FLOAT_BITS_META),
        )),
    );
    // The compile-time diagnostic channel. Every compiler-side typed
    // diagnostic (the fine categories plus the legacy invalid-form
    // shape) leaves the compiler through this one native — without it
    // the compiler's failures degrade into a symbol lookup error.
    register_into.set_fn(
        "compiler/fail".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/fail", move |args, engine| {
                Err(compiler_fail(args, engine)?)
            })
            .with_metadata(&COMPILER_FAIL_META),
        )),
    );
    // The install hooks resolve the target env from the calling engine at
    // call time (`engine.env()`): capturing the root env here would make
    // an opaque native closure an outside root for the context's whole
    // environment graph, and the collector could never see it die
    // (WP-05, ADR-031). Both hooks run with the installing engine, whose
    // root env is exactly the env the capture used to name.
    register_into.set_fn(
        "compiler/install-rules".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/install-rules", |args, engine| {
                install_rules(args, engine.env().clone())?;
                Ok(Value::Nil)
            })
            .with_metadata(&COMPILER_INSTALL_RULES_META),
        )),
    );
    register_into.set_fn(
        "compiler/install-macro".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/install-macro", |args, engine| {
                install_macro(args, engine.env().clone(), engine)?;
                Ok(Value::Nil)
            })
            .with_metadata(&COMPILER_INSTALL_MACRO_META),
        )),
    );
    register_into.set_fn(
        "compiler/attached-doc".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/attached-doc", |args, engine| {
                compiler_attached_doc(args, engine)
            })
            .with_metadata(&COMPILER_ATTACHED_DOC_META),
        )),
    );
    // ADR-089 轨道A / ADR-090 §2.1: the compile-time lexical syntax
    // frame. The frame stack is the with-syntax seam's only authority:
    // handlers are bound here, never into an env slot, so a raw block's
    // expansion is resolvable exactly while its with-syntax body
    // compiles.
    register_into.set_fn(
        "compiler/syntax-frame-begin".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/syntax-frame-begin", |args, _| {
                super::syntax_frame::frame_begin(args)
            })
            .with_metadata(&COMPILER_SYNTAX_FRAME_BEGIN_META),
        )),
    );
    register_into.set_fn(
        "compiler/syntax-frame-end".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/syntax-frame-end", |args, _| {
                super::syntax_frame::frame_end(args)
            })
            .with_metadata(&COMPILER_SYNTAX_FRAME_END_META),
        )),
    );
    register_into.set_fn(
        "compiler/install-tag-handler".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/install-tag-handler", |args, engine| {
                super::syntax_frame::install_tag_handler(args, engine)
            })
            .with_metadata(&COMPILER_INSTALL_TAG_HANDLER_META),
        )),
    );
    register_into.set_fn(
        "compiler/expand-tag".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/expand-tag", |args, engine| {
                super::syntax_frame::expand_tag(args, engine)
            })
            .with_metadata(&COMPILER_EXPAND_TAG_META),
        )),
    );
    // ADR-089 §2.3: the Assembly lane reader — the trusted route every
    // with-assembly lane read calls through. It registers ONCE, here,
    // at mechanism initialization, into the shared base env's private
    // defsite lane under ONE fixed key no source spelling can carry
    // (the `,` mark): the compiler's emitted call head is that marker
    // spelling, the VM's defsite slot route resolves it from every
    // runtime frame's chain, and a fresh process re-registers the same
    // entry at boot — so a serialized artifact's marker call resolves
    // after a wire reload exactly as it did at compile time, never a
    // silent symbol-not-found. The native is only the ROUTE: the lane
    // read takes the VERIFIED declaration the pre-check returned (no
    // name is re-resolved mid-frame), so one verified declaration serves
    // every dynamic lane and no later side effect can mix generations.
    register_into.set_defsite(
        "compiler/assembly-lane,ds-lane",
        Some(Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/assembly-lane", |args, engine| {
                super::assembly::assembly_lane(args, engine)
            })
            .with_metadata(&COMPILER_ASSEMBLY_LANE_META),
        ))),
        None,
    );
    // ADR-089 §2.3: the declaration seal (defassembly's ONE minting
    // step — an opaque declaration object carrying its lanes and its
    // explicit local/locked version source) and the version check
    // (with-assembly's single pre-lane verification, which returns the
    // verified declaration every dynamic lane then reads) — the same
    // trusted defsite-lane route as the lane reader: registered once at
    // boot, marker-keyed, never a shadowable name.
    register_into.set_defsite(
        "compiler/assembly-seal,ds-lane",
        Some(Value::NativeFunction(Arc::new(NativeFn::new(
            "compiler/assembly-seal",
            |args, engine| super::assembly::assembly_seal(args, engine),
        )))),
        None,
    );
    register_into.set_defsite(
        "compiler/assembly-check,ds-lane",
        Some(Value::NativeFunction(Arc::new(NativeFn::new(
            "compiler/assembly-check",
            |args, engine| super::assembly::assembly_check(args, engine),
        )))),
        None,
    );
    // The compile face's declaration data reader: the view the
    // `with-assembly` expansion resolves lanes and the version pin
    // through. A plain compiler-env function (the compiler's own
    // surface, not a runtime frame route), but still only accepts a
    // declaration object — user data cannot impersonate one.
    register_into.set_fn(
        "compiler/assembly-view".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/assembly-view", |args, engine| {
                super::assembly::assembly_view(args, engine)
            })
            .with_metadata(&COMPILER_ASSEMBLY_VIEW_META),
        )),
    );
    register_into.set_fn(
        "compiler/shape-macros".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/shape-macros", |args, engine| {
                compiler_shape_macros(args, engine)
            })
            .with_metadata(&COMPILER_SHAPE_MACROS_META),
        )),
    );
    register_into.set_fn(
        "compiler/macro-value".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/macro-value", |args, engine| {
                super::frontend::macro_from_artifact(args, engine)
            })
            .with_metadata(&COMPILER_MACRO_VALUE_META),
        )),
    );
    register_into.set_fn(
        "compiler/rules-value".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/rules-value", |args, engine| {
                super::frontend::rules_value(args, engine)
            })
            .with_metadata(&COMPILER_RULES_VALUE_META),
        )),
    );
    register_into.set_fn(
        "compiler/import-macros".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/import-macros", |args, engine| {
                compiler_import_macros(args, engine)
            })
            .with_metadata(&COMPILER_IMPORT_MACROS_META),
        )),
    );
    register_into.set_fn(
        "compiler/default-typecheck-mode".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/default-typecheck-mode", |args, engine| {
                if !args.is_empty() {
                    return Err(EvalError::wrong_arg_count(0, args.len()));
                }
                Ok(match engine.default_typecheck_mode() {
                    Some(mode) => Value::Keyword(mode.into()),
                    None => Value::Nil,
                })
            })
            .with_metadata(&COMPILER_DEFAULT_TYPECHECK_MODE_META),
        )),
    );
    register_into.set_fn(
        "compiler/warn".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("compiler/warn", |args, engine| {
                if args.len() != 1 {
                    return Err(EvalError::wrong_arg_count(1, args.len()));
                }
                let msg = match &args[0] {
                    Value::String(s) => s.as_str().to_string(),
                    other => other.to_string(),
                };
                engine.emit_compile_warning(&msg);
                Ok(Value::Nil)
            })
            .with_metadata(&COMPILER_WARN_META),
        )),
    );
}

/// Install the interpreted frontend bundle into `ctx`: every part is
/// parsed and run through the standard Rust loader exactly once per
/// registration, so `zi-read`, `zi-expand`, `zi-apply` and `zio--compile`
/// exist as ordinary globals. Each part's registration is recorded as a
/// trusted implementation source — exact ids, never filename guesses —
/// so diagnostics re-frontend span errors to the target form.
/// ADR-087 §3 Shape 编译期接缝：`(compiler/shape-macros shape)` 装载
/// `zio/shape/<shape>`（v1 仅 `cl`）并返回其导出表里的宏值对
/// `[name macro-value ...]`，供 `zc-module` 在编译模块体之前把 Shape
/// 宏放进编译态——VM 面的宏只能在编译期展开（`call_value` 对宏值只
/// 返回展开式不求值），而编译期宏查找只走根 env，Shape 的运行期绑定
/// 又必须留在模块 env（不进全局），所以宏值经此原语进入编译态表。
///
/// 装载走 `ensure_module_loaded`：与运行期 require 同一条路径、同一
/// ModuleTable 缓存——编译期装载先到，运行期 require 命中缓存拿到同
/// 一模块实例；绝不另写任何 env 槽，导出表只读（`get_fn_owned`）。
fn compiler_shape_macros(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let shape = match args.first() {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Symbol(s)) => s.as_str(),
        Some(Value::Keyword(k)) => k.as_str(),
        Some(other) => {
            return Err(EvalError::invalid_form(format!(
                "compiler/shape-macros needs a shape name, got {other:?}"
            )));
        }
        None => {
            return Err(EvalError::invalid_form(
                "compiler/shape-macros needs a shape name".to_string(),
            ));
        }
    };
    let shape_path = match shape {
        "cl" => "std/shape/cl",
        "scheme" => "std/shape/scheme",
        _ => return Ok(Value::Nil),
    };
    let segments = crate::module::module_path_segments(shape_path);
    let module =
        crate::special::module_forms::ensure_module_loaded(engine, Some(shape_path), &segments)?;
    let mut pairs = Vec::with_capacity(module.exports.len() * 2);
    for name in &module.exports {
        // A Shape export lands in the consumer's FUNCTION slot only when
        // it is a macro or function the shape module OWNS in its fn slot
        // (双槽保真). Value-slot-only exports are runtime data — the
        // compiler has nothing to expand with, so they are skipped here;
        // the runtime require still imports them.
        if let Some(Value::Macro(m)) = module.env.get_fn_owned(name) {
            pairs.push(Value::String((name.clone()).into()));
            pairs.push(Value::Macro(m));
        }
    }
    Ok(Value::Vector(Arc::new(im::Vector::from(pairs))))
}
/// ADR-087 §3 / ADR-087 D4.3 编译期导入接缝: ONE header `require` or
/// `reexport` clause datum goes in, the vector of
/// `[landing-name fn-slot-value]` pairs its specs actually land comes
/// out — the fn-slot value is nil when the landing occupies the value
/// slot only. The selection rides the SAME loader/select seam the
/// runtime require uses (`parse_require_spec` + `ensure_module_loaded`,
/// shared ModuleTable cache; `:refer`/`:refer :all` minus `:exclude`,
/// `:rename` applied to the landing name), and the claim is by LANDING
/// NAME regardless of slot — the same rule the runtime shape fallback
/// skip applies — so a non-macro import claims its name against the
/// Shape supply exactly like a macro does. Read-only: nothing is
/// installed into any env or scope; the runtime require stays the
/// authority for conflicts and non-exported names.
fn compiler_import_macros(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let clause = match args.first() {
        Some(value) => crate::macros::value_to_sexp(value)?,
        None => return Err(EvalError::wrong_arg_count_min(1, args.len())),
    };
    let items = match &clause {
        Sexp::List(items, _) | Sexp::Vector(items, _) => items,
        _ => return Ok(Value::Vector(Arc::new(im::Vector::new()))),
    };
    let Some(Sexp::Symbol(head, _)) = items.front() else {
        return Ok(Value::Vector(Arc::new(im::Vector::new())));
    };
    let mut pairs: Vec<Value> = Vec::new();
    match head.as_str() {
        "require" => {
            for spec in items.iter().skip(1) {
                // The runtime header parser stays the authority for
                // malformed payloads; the compile face skips them.
                let Ok(spec) = crate::module::parse_require_spec(spec) else {
                    continue;
                };
                collect_spec_claims(&spec, engine, &mut pairs);
            }
        }
        "reexport" => {
            for entry in items.iter().skip(1) {
                let inner = match entry {
                    Sexp::List(inner, _) | Sexp::Vector(inner, _) if !inner.is_empty() => inner,
                    _ => continue,
                };
                let Some(path) = inner.front().and_then(|p| match p {
                    Sexp::Symbol(s, _) | Sexp::Keyword(s, _) => Some(s.clone()),
                    _ => None,
                }) else {
                    continue;
                };
                let names = match inner.get(1) {
                    None => None,
                    Some(list) => match symbol_datum_names(list) {
                        Some(names) => Some(names),
                        None => continue,
                    },
                };
                let segments = crate::module::module_path_segments(&path);
                let Ok(module) = crate::special::module_forms::ensure_module_loaded(
                    engine,
                    Some(&path),
                    &segments,
                ) else {
                    continue;
                };
                let selected = names.unwrap_or_else(|| module.exports.clone());
                for name in selected {
                    push_landed_claim(&module, &name, &name, &mut pairs);
                }
            }
        }
        _ => {}
    }
    Ok(Value::Vector(Arc::new(im::Vector::from(pairs))))
}

/// Push one landing name's claim: the fn-slot value the source module
/// owns (macro or function), or nil when the landing occupies the value
/// slot only — the NAME claims either way, matching the runtime
/// fallback skip. An earlier spec wins the name, matching the runtime
/// import-conflict order.
fn push_landed_claim(
    module: &crate::module::Module,
    source: &str,
    name: &str,
    pairs: &mut Vec<Value>,
) {
    if pairs
        .iter()
        .any(|v| matches!(v, Value::String(s) if s == name))
    {
        return;
    }
    pairs.push(Value::String((name.to_string()).into()));
    pairs.push(module.env.get_fn_owned(source).unwrap_or(Value::Nil));
}

/// Push the claims one require spec lands into the compile-time pair
/// list. The module load is best-effort: a module the runtime require
/// will refuse (missing file, unknown name) is skipped here so the
/// runtime require stays the authority for the typed error.
fn collect_spec_claims(
    spec: &crate::module::RequireSpec,
    engine: &dyn EvalEngine,
    pairs: &mut Vec<Value>,
) {
    // ADR-087 D4.3: a foreign spec never claims compile-time macros —
    // probing a vendored bundle would run JS at compile time, and a
    // foreign require is `:as`-only anyway (no bare names land). The
    // runtime require stays the authority for what the alias installs.
    if spec.foreign.is_some() || spec.refer.is_none() {
        return;
    }
    let segments = crate::module::module_path_segments(&spec.path);
    let Ok(module) =
        crate::special::module_forms::ensure_module_loaded(engine, Some(&spec.path), &segments)
    else {
        return;
    };
    for (source, target) in spec.landing_names(&module.exports) {
        push_landed_claim(&module, source, target, pairs);
    }
}

/// The symbol/keyword names of a datum list (a reexport `[names]`
/// payload). `None` when the datum is not a sequential list of symbols.
fn symbol_datum_names(list: &Sexp) -> Option<Vec<String>> {
    let items = match list {
        Sexp::List(items, _) | Sexp::Vector(items, _) => items,
        _ => return None,
    };
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Sexp::Symbol(s, _) | Sexp::Keyword(s, _) => names.push(s.clone()),
            _ => return None,
        }
    }
    Some(names)
}
/// Install the self-hosted compiler frontend.
///
/// When `assets/compiler/compiler.zbw1.b64` was present at build time
/// (`cfg(has_compiler_zbw1)`), installs the precompiled bytecode compiler
/// directly from zero-copy `ZBW1` bytes. Otherwise falls back transparently to
/// [`bootstrap_compiler_stage0`] (AST-interpreting the compiler source parts).
pub fn bootstrap_compiler(ctx: &EvalContext) -> Result<(), EvalError> {
    #[cfg(has_compiler_zbw2)]
    {
        static COMPILER_ARTIFACT: std::sync::OnceLock<Result<ModuleArtifact, String>> =
            std::sync::OnceLock::new();
        let artifact = COMPILER_ARTIFACT
            .get_or_init(|| {
                ModuleArtifact::from_wire_zbw2_with_options(
                    crate::compiler_artifact_zbw2(),
                    zio_zbw::DecodeOptions {
                        load_spans: false,
                        load_docs: false,
                        ..zio_zbw::DecodeOptions::default()
                    },
                )
                .map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(|msg| EvalError::custom(msg.clone()))?
            .clone();
        return super::frontend::install_compiled_compiler_artifact(ctx, artifact);
    }
    #[cfg(all(not(has_compiler_zbw2), has_compiler_zbw1))]
    {
        let artifact = ModuleArtifact::from_wire_bin(crate::compiler_artifact_zbw1())?;
        return super::frontend::install_compiled_compiler_artifact(ctx, artifact);
    }
    #[cfg(all(not(has_compiler_zbw2), not(has_compiler_zbw1)))]
    {
        bootstrap_compiler_stage0(ctx)
    }
}

// Pre-expand stdlib control macros (`let*`, `cond`, `and`, `or`) once at
// Stage-0 bootstrap time so the AST-interpreted compiler bundle does not
// re-invoke the VM macro expander on every token and AST node it compiles.

fn stage0_gensym(span: Option<crate::span::Span>) -> Sexp {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Sexp::Symbol(format!("__s0_g{id}"), span)
}

fn sexp_list(elems: impl IntoIterator<Item = Sexp>, span: Option<crate::span::Span>) -> Sexp {
    let mut out = im::Vector::new();
    for e in elems {
        out.push_back(e);
    }
    Sexp::List(out, span)
}

/// Direct Rust syntactic expansion for the 4 core control macros (`and`, `or`,
/// `cond`, `let*`) during Stage-0 compiler bootstrap, semantically identical to
/// `assets/std/core.zio` without invoking the VM macro expander + Sexp/Value
/// marshaling thousands of times on every cold process launch.
fn fast_expand_stage0_control_macro(
    head: &str,
    items: &im::Vector<Sexp>,
    span: Option<crate::span::Span>,
) -> Option<Sexp> {
    let argc = items.len().saturating_sub(1);
    match head {
        "and" => match argc {
            0 => Some(Sexp::Boolean(true)),
            1 => Some(items[1].clone()),
            _ => {
                let mut acc = items[items.len() - 1].clone();
                for i in (1..items.len() - 1).rev() {
                    let g = stage0_gensym(span);
                    let binding = sexp_list([sexp_list([g.clone(), items[i].clone()], span)], span);
                    let branch =
                        sexp_list([Sexp::Symbol("if".into(), span), g.clone(), acc, g], span);
                    acc = sexp_list([Sexp::Symbol("let".into(), span), binding, branch], span);
                }
                Some(acc)
            }
        },
        "or" => match argc {
            0 => Some(Sexp::Nil),
            1 => Some(items[1].clone()),
            _ => {
                let mut acc = items[items.len() - 1].clone();
                for i in (1..items.len() - 1).rev() {
                    let g = stage0_gensym(span);
                    let binding = sexp_list([sexp_list([g.clone(), items[i].clone()], span)], span);
                    let branch =
                        sexp_list([Sexp::Symbol("if".into(), span), g.clone(), g, acc], span);
                    acc = sexp_list([Sexp::Symbol("let".into(), span), binding, branch], span);
                }
                Some(acc)
            }
        },
        "cond" => {
            let mut acc = Sexp::Nil;
            for i in (1..items.len()).rev() {
                let Sexp::List(clause, cspan) = &items[i] else {
                    return None;
                };
                if clause.is_empty() {
                    return None;
                }
                let test = &clause[0];
                let is_else = matches!(test, Sexp::Symbol(s, _) if s == "else");
                if is_else {
                    acc = match clause.len() {
                        1 => Sexp::Nil,
                        2 => clause[1].clone(),
                        _ => {
                            let mut body = im::Vector::new();
                            body.push_back(Sexp::Symbol("do".into(), *cspan));
                            for expr in clause.iter().skip(1) {
                                body.push_back(expr.clone());
                            }
                            Sexp::List(body, *cspan)
                        }
                    };
                } else if clause.len() == 1 {
                    let g = stage0_gensym(*cspan);
                    let binding = sexp_list([sexp_list([g.clone(), test.clone()], *cspan)], *cspan);
                    let branch = sexp_list(
                        [Sexp::Symbol("if".into(), *cspan), g.clone(), g, acc],
                        *cspan,
                    );
                    acc = sexp_list(
                        [Sexp::Symbol("let".into(), *cspan), binding, branch],
                        *cspan,
                    );
                } else {
                    let then_expr = if clause.len() == 2 {
                        clause[1].clone()
                    } else {
                        let mut body = im::Vector::new();
                        body.push_back(Sexp::Symbol("do".into(), *cspan));
                        for expr in clause.iter().skip(1) {
                            body.push_back(expr.clone());
                        }
                        Sexp::List(body, *cspan)
                    };
                    acc = sexp_list(
                        [
                            Sexp::Symbol("if".into(), *cspan),
                            test.clone(),
                            then_expr,
                            acc,
                        ],
                        *cspan,
                    );
                }
            }
            Some(acc)
        }
        "let*" => {
            if items.len() < 3 {
                return None;
            }
            let pairs: Vec<Sexp> = match &items[1] {
                Sexp::Nil => Vec::new(),
                Sexp::List(ps, _) => ps.iter().cloned().collect(),
                _ => return None,
            };
            let mut body_tail = im::Vector::new();
            for expr in items.iter().skip(2) {
                body_tail.push_back(expr.clone());
            }
            if pairs.is_empty() {
                let mut let_form = im::Vector::new();
                let_form.push_back(Sexp::Symbol("let".into(), span));
                let_form.push_back(Sexp::List(im::Vector::new(), span));
                let_form.append(body_tail);
                return Some(Sexp::List(let_form, span));
            }
            let last_pair = pairs.last().unwrap().clone();
            let mut acc_form = im::Vector::new();
            acc_form.push_back(Sexp::Symbol("let".into(), span));
            acc_form.push_back(sexp_list([last_pair], span));
            acc_form.append(body_tail);
            let mut acc = Sexp::List(acc_form, span);
            for pair in pairs[..pairs.len() - 1].iter().rev() {
                acc = sexp_list(
                    [
                        Sexp::Symbol("let".into(), span),
                        sexp_list([pair.clone()], span),
                        acc,
                    ],
                    span,
                );
            }
            Some(acc)
        }
        _ => None,
    }
}

fn pre_expand_stage0_sexp(
    sexp: Sexp,
    env: &Gc<crate::env::Env>,
    engine: &dyn EvalEngine,
) -> Result<Sexp, EvalError> {
    match sexp {
        Sexp::List(items, span) if !items.is_empty() => {
            if let Sexp::Symbol(head, _) = &items[0] {
                match head.as_str() {
                    "quote" | "quasiquote" => return Ok(Sexp::List(items, span)),
                    "let*" | "cond" | "and" | "or" => {
                        if let Some(expanded) =
                            fast_expand_stage0_control_macro(head.as_str(), &items, span)
                        {
                            return pre_expand_stage0_sexp(expanded, env, engine);
                        }
                        let args: Vec<Sexp> = items.iter().skip(1).cloned().collect();
                        if let Some(expanded) =
                            crate::macros::try_expand_by_name(head, &args, env, engine)?
                        {
                            return pre_expand_stage0_sexp(expanded, env, engine);
                        }
                    }
                    "defun" if items.len() >= 4 => {
                        let mut out = im::Vector::new();
                        out.push_back(items[0].clone());
                        out.push_back(items[1].clone());
                        out.push_back(items[2].clone());
                        for item in items.iter().skip(3) {
                            out.push_back(pre_expand_stage0_sexp(item.clone(), env, engine)?);
                        }
                        return Ok(Sexp::List(out, span));
                    }
                    "fn" if items.len() >= 3 => {
                        let mut out = im::Vector::new();
                        out.push_back(items[0].clone());
                        out.push_back(items[1].clone());
                        for item in items.iter().skip(2) {
                            out.push_back(pre_expand_stage0_sexp(item.clone(), env, engine)?);
                        }
                        return Ok(Sexp::List(out, span));
                    }
                    "let" | "loop" if items.len() >= 3 => {
                        let mut out = im::Vector::new();
                        out.push_back(items[0].clone());
                        let bindings = match &items[1] {
                            Sexp::List(pairs, bspan) => {
                                let mut new_pairs = im::Vector::new();
                                for pair in pairs {
                                    match pair {
                                        Sexp::List(p, pspan) if p.len() == 2 => {
                                            let mut np = im::Vector::new();
                                            np.push_back(p[0].clone());
                                            np.push_back(pre_expand_stage0_sexp(
                                                p[1].clone(),
                                                env,
                                                engine,
                                            )?);
                                            new_pairs.push_back(Sexp::List(np, *pspan));
                                        }
                                        other => new_pairs.push_back(other.clone()),
                                    }
                                }
                                Sexp::List(new_pairs, *bspan)
                            }
                            other => other.clone(),
                        };
                        out.push_back(bindings);
                        for item in items.iter().skip(2) {
                            out.push_back(pre_expand_stage0_sexp(item.clone(), env, engine)?);
                        }
                        return Ok(Sexp::List(out, span));
                    }
                    _ => {}
                }
            }
            let mut out = im::Vector::new();
            for item in items {
                out.push_back(pre_expand_stage0_sexp(item, env, engine)?);
            }
            Ok(Sexp::List(out, span))
        }
        Sexp::Vector(items, span) => {
            let mut out = im::Vector::new();
            for item in items {
                out.push_back(pre_expand_stage0_sexp(item, env, engine)?);
            }
            Ok(Sexp::Vector(out, span))
        }
        Sexp::Set(items, span) => {
            let mut out = im::Vector::new();
            for item in items {
                out.push_back(pre_expand_stage0_sexp(item, env, engine)?);
            }
            Ok(Sexp::Set(out, span))
        }
        Sexp::Map(pairs, span) => {
            let mut out = im::Vector::new();
            for (k, v) in pairs {
                out.push_back((
                    pre_expand_stage0_sexp(k, env, engine)?,
                    pre_expand_stage0_sexp(v, env, engine)?,
                ));
            }
            Ok(Sexp::Map(out, span))
        }
        other => Ok(other),
    }
}

/// Always bootstrap the Stage-0 AST-interpreted compiler from source.
/// Used by [`self_build`] so the self-hosting fixed-point proof always starts
/// from Stage-0 source even when `compiler.zbw1.b64` is embedded.
pub fn bootstrap_compiler_stage0(ctx: &EvalContext) -> Result<(), EvalError> {
    let mut names = Vec::new();
    for (name, part) in COMPILER_PARTS {
        let id = ctx
            .source_map()
            .register(name.to_string(), part.to_string());
        record_bundle_source(ctx.source_map(), id);
        let forms = crate::reader::reader::read_program_with_source(part, id)
            .map_err(|error| error.into_eval(name))?;
        for form in forms {
            if let Sexp::List(items, _) = &form {
                if let (Some(Sexp::Symbol(head, _)), Some(Sexp::Symbol(name, _))) =
                    (items.get(0), items.get(1))
                    && matches!(head.as_str(), "def" | "defun" | "defmacro")
                {
                    names.push(name.clone());
                }
            }
            let expanded = pre_expand_stage0_sexp(form, &ctx.compiler_env, ctx)?;
            crate::eval::eval_in_env(&expanded, ctx, &ctx.compiler_env)?;
        }
    }
    *ctx.installed_bundle_names.borrow_mut() = names;
    Ok(())
}

fn call_frontend(
    function: Value,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    let _handles = crate::interpreter::HandleScope::enter();
    // ADR-089/090: each independent frontend call bounds its own tag
    // resolution — a with-syntax frame opened by this unit is invisible
    // to a nested compile (a handler requiring another module), and an
    // outer unit's assembly never leaks into this one.
    let _frontend_base = super::syntax_frame::FrontendBase::enter();
    call_value(function, args, engine)
}

/// The capability name a compiler-less host's runtime reentry refuses
/// with: source and code-data evaluation require the compiled frontend,
/// and there is no AST fallback (ADR-021).
const FRONTEND_CAPABILITY: &str = "CompilerFrontend";

/// Resolve one frontend entry through the engine's private compiler env.
/// The ONE runtime reentry seam for source and code data (ADR-021: the VM
/// is the sole semantic authority for scripts, the REPL, `require`,
/// `eval` and `load`; the AST evaluator remains only the stage-0
/// mechanism that installs the compiler itself). A missing frontend — an
/// engine without a compiler env, or one whose bootstrap never installed
/// the bundle — is the typed capability refusal, never an AST fallback.
fn frontend_fn(engine: &dyn EvalEngine, name: &str) -> Result<Value, EvalError> {
    let compiler_env = engine
        .compiler_env()
        .ok_or_else(|| EvalError::capability_denied(FRONTEND_CAPABILITY))?;
    // B5 (ADR-044): bundle functions live in the function slot — head
    // order (fns first, value fallback for the pre-flip layout).
    compiler_env
        .get_fn(name)
        .or_else(|| compiler_env.get(name))
        .ok_or_else(|| EvalError::capability_denied(FRONTEND_CAPABILITY))
}

/// Run `source` against the engine through the compiled path (ADR-021:
/// the VM is the sole semantic authority for scripts, the REPL and
/// `require`).
///
/// Each top-level form is compiled and executed in order — the REPL
/// discipline. Compiling per form (not per file) keeps load-time
/// semantics: a `(load ...)` or in-file `defmacro` is *installed* by
/// the time the next form is compiled, exactly as sequential AST
/// evaluation behaved. Whole-file compilation stays available through
/// `compile_source` for AOT artifacts, where the file must satisfy the
/// usual compile-file rule that macros exist before use.
///
/// Top-level defs land in the ambient environment, so separately run
/// units share state the same way sequential AST evaluation did — see
/// `vm_loader_contract.rs`.
///
/// This is the engine trait face of the loader: the runtime reentry
/// natives (`eval`, `load`) hold `&dyn EvalEngine`, and the trait
/// surface (`compiler_env`, `source_map`, `observation`, `env`) is the
/// whole loader needs — no context downcast, no second evaluator.
pub fn run_source(engine: &dyn EvalEngine, name: &str, source: &str) -> Result<Value, EvalError> {
    run_source_with(engine, name, source, true)
}

/// The SCRIPT face of a source unit (`load`): the text is spliced and run
/// form by form, and a module header is refused before any side effect —
/// loading never establishes a module identity (ADR-098).
pub fn run_script_source(
    engine: &dyn EvalEngine,
    name: &str,
    source: &str,
) -> Result<Value, EvalError> {
    run_source_with(engine, name, source, false)
}

fn run_source_with(
    engine: &dyn EvalEngine,
    name: &str,
    source: &str,
    allow_module: bool,
) -> Result<Value, EvalError> {
    let source_id = engine
        .source_map()
        .register(name.to_string(), source.to_string());
    let zi_read = frontend_fn(engine, "zi-read")?;
    let _source_guard = CompilationSourceGuard::enter(engine, source_id);
    let forms = call_frontend(
        zi_read,
        vec![
            Value::String(source.into()),
            Value::Integer(source_id.0 as i64),
        ],
        engine,
    )?;
    let Value::Vector(forms) = forms else {
        return Err(EvalError::custom(
            "zi-read did not return a vector of forms",
        ));
    };
    if forms.is_empty() {
        return Ok(Value::Nil);
    }
    run_forms(engine, name, source, &forms, 0, None, true, allow_module)
}

/// Evaluate ONE code-data form on the compiled path — the runtime
/// reentry face for `eval` and the Where predicate positions. The datum
/// converts through the trusted syntax bridge (`SyntaxNode::from_sexp`,
/// the exact node shape the reader emits — no print/reparse round-trip),
/// then compiles and executes exactly like a one-form `run_source` unit:
/// same per-form discipline, same ambient environment, same budgets,
/// continuation barrier and pause capture.
///
/// A datum whose spans point at a registered source keeps that unit's
/// identity — the registered file is taken as a shared owned handle
/// (`shared_source`, an O(1) `Arc` clone), never cloned per call and
/// never held under the SourceMap lock: compilation reenters the map
/// (provenance bind, span decoding), so no lock may be held across the
/// run. The compiled unit carries `:source nil`: the registration
/// itself is the provenance, so a repeated `eval`/Where judgment pays
/// O(datum), not O(file), and the execution bind neither re-registers
/// nor re-parses the file. Pause stamps still carry the text (cloned
/// only when a pause is actually taken).
pub fn eval_datum(engine: &dyn EvalEngine, name: &str, sexp: &Sexp) -> Result<Value, EvalError> {
    // ADR-087 定义处卫生: the datum seam refuses a published lane key
    // before compilation — the VM resolves marker spellings through the
    // private lane, so only a hygiene-lowered DsRef node may reach it.
    crate::hygiene::refuse_defsite_datum(sexp)?;
    let node = crate::syntax::SyntaxNode::from_sexp(sexp).to_value();
    let span = sexp.span().filter(|span| !span.is_dummy());
    let origin_id = span
        .map(|span| span.source_id)
        .filter(|id| *id != crate::span::SourceId::NONE);
    let _source_guard = origin_id.map(|id| CompilationSourceGuard::enter(engine, id));
    let forms = im::Vector::unit(node);
    match origin_id {
        Some(id) => {
            let file = engine
                .source_map()
                .shared_source(id)
                .ok_or_else(|| EvalError::custom("eval datum span names an unregistered source"))?;
            run_forms(
                engine,
                &file.name,
                &file.source,
                &forms,
                0,
                None,
                false,
                false,
            )
        }
        None => run_forms(engine, name, "", &forms, 0, None, false, false),
    }
}

/// Stamp a bare engine pause (WP-06 slice 3, ADR-032) with the program
/// bookmark: which source it belongs to and which form the run continues
/// from once the captured form's rest completes.
fn stamp_pause(
    state: &mut crate::vm::engine::PausedRunState,
    name: &str,
    source: &str,
    next_form: usize,
) -> EvalError {
    state.source_name = name.to_string();
    state.source_text = source.to_string();
    state.next_form = next_form;
    EvalError::Paused {
        state: Box::new(state.clone()),
        span: crate::error::SpanContext::DUMMY,
    }
}

/// The execution loop shared by `run_source` and `resume_source`: one
/// whole-file unit for a module source (ADR-098 file header), otherwise
/// one compiled unit per top-level form. `start_form` is where the
/// remaining-forms iteration begins; `resume` carries the captured rest of
/// an interrupted form, executed first. The execution gate opens only
/// around `execute_module`, so a pause requested during compilation defers
/// to the next execution checkpoint instead of freezing the compiler
/// mid-expansion (ADR-032).
fn run_forms(
    engine: &dyn EvalEngine,
    name: &str,
    source: &str,
    forms: &im::Vector<Value>,
    start_form: usize,
    resume: Option<crate::vm::engine::Continuation>,
    carry_source: bool,
    allow_module: bool,
) -> Result<Value, EvalError> {
    let _layer_reg = engine
        .layer_registry()
        .map(crate::zos::layer::ScopedLayerRegistry::enter);
    let zio_compile = frontend_fn(engine, "zio--compile")?;
    // ADR-098: classify the unit BEFORE anything compiles or runs. The scan
    // refuses a second or misplaced module header, a declaration inside a
    // module body, and a headerless unit's export/reexport, so an invalid
    // unit never reaches the compiler or runs a side effect. A resumed unit
    // was classified by its first run — the scan is not repeated for it.
    let module_unit = if resume.is_none() {
        let unit = scan_unit_forms(forms)?;
        if unit.module.is_some() && !allow_module {
            return Err(EvalError::invalid_form(
                "a module header is only legal in a file loaded as a module; load and eval never establish a module identity (ADR-098)",
            ));
        }
        unit.module.is_some()
    } else {
        false
    };
    let mut last = Value::Nil;
    if let Some(continuation) = resume {
        last = match crate::vm::engine::run_loop_resumed(engine, &continuation) {
            Ok(value) => value,
            Err(EvalError::Paused { state, .. }) => {
                let mut state = *state;
                let next = state.next_form;
                return Err(stamp_pause(&mut state, name, source, next));
            }
            Err(e) => return Err(e),
        };
    }
    if module_unit {
        let unit: im::Vector<Value> = forms.clone();
        let anchor = forms.front().expect("module_unit checked a first form");
        return compile_and_run_unit(
            engine,
            name,
            source,
            unit,
            anchor,
            forms.len(),
            carry_source,
            &zio_compile,
        );
    }
    // ADR-093 §3: a source unit's top-level declares are legal in ANY
    // position and lift onto the declaration state before the remaining
    // forms compile — but this loop compiles one form at a time, so the
    // state would die with the form that carried it. The same declare
    // prepass the compiler applies (zd-strip-top, exposed as
    // zio--top-declares) collects the unit's declares once; they prepend
    // every per-form compile call below. Execution stays strictly
    // form-by-form: macro/require turn order and pause/resume are
    // untouched, only the compile INPUT gains the lifted declares.
    let top_declares = frontend_fn(engine, "zio--top-declares")?;
    let unit_declares = match call_frontend(
        top_declares,
        vec![Value::Vector(Arc::new(forms.clone()))],
        engine,
    ) {
        Ok(Value::Vector(declares)) => (*declares).clone(),
        Ok(_) => {
            return Err(EvalError::custom(
                "zio--top-declares did not return a vector of forms",
            ));
        }
        Err(e) => return Err(e),
    };
    for (index, form) in forms.iter().enumerate().skip(start_form) {
        let mut unit = unit_declares.clone();
        unit.push_back(form.clone());
        last = compile_and_run_unit(
            engine,
            name,
            source,
            unit,
            form,
            index + 1,
            carry_source,
            &zio_compile,
        )?;
    }
    Ok(last)
}

/// ADR-098: classify one source unit's forms for the VM face. The forms
/// are syntax nodes; their Sexp view is built once and handed to the ONE
/// source-unit classifier (`module::scan_source_unit`). The compiler keeps
/// the node forms it was given, so nothing is converted twice.
fn scan_unit_forms(forms: &im::Vector<Value>) -> Result<crate::module::SourceUnit, EvalError> {
    let mut sexps = Vec::with_capacity(forms.len());
    for form in forms {
        let node = crate::syntax::SyntaxNode::from_value(form)
            .ok_or_else(|| EvalError::invalid_form("source form is not a syntax node"))?;
        sexps.push(node.to_sexp()?);
    }
    crate::module::scan_source_unit(&sexps)
}

/// Compile and execute ONE source unit: a script's `declares + form` slice,
/// or a module file's whole form vector. The depth-ceiling suspension and
/// the pause gate wrap exactly the compile call (ADR-032); the source text
/// rides the artifact as provenance when `carry_source` is set.
#[allow(clippy::too_many_arguments)]
fn compile_and_run_unit(
    engine: &dyn EvalEngine,
    name: &str,
    source: &str,
    unit: im::Vector<Value>,
    anchor: &Value,
    next_form: usize,
    carry_source: bool,
    zio_compile: &Value,
) -> Result<Value, EvalError> {
    // The depth ceiling is suspended for the compile call itself: the
    // frontend is trusted machinery whose own recursion must not eat
    // the host's budget for *user* nesting (the AST era armed budgets
    // only after bootstrap, for the same reason). Fuel stays armed —
    // it bounds user macro bodies expanding here, and is the hook the
    // complete compile-budget contract will tighten.
    //
    // The suspension happens ONLY at a fresh run boundary:
    // `set_depth_ceiling` also zeroes the live depth counter, and a
    // runtime reentry (`eval`, `load`, a Where predicate form) runs
    // inside outer frames whose DepthGuards would then underflow the
    // counter on drop. A nested reentry's compile recursion mirrors
    // the datum's own nesting — user work — and charges against the
    // user's ceiling like any other call.
    let user_depth = engine.observation().depth_ceiling();
    let at_run_boundary = engine.observation().depth_reached() == 0;
    if at_run_boundary {
        engine.observation().set_depth_ceiling(0);
    }
    let pause_request = engine.observation().pause_request();
    if let Some(request) = &pause_request {
        request.exec_gate.store(false, Ordering::Relaxed);
    }
    // ADR-089/090: the lexical syntax frame stack is scoped to one
    // top-level form's compilation — an error escaping between frame
    // open and close truncates back to the entry depth on drop, so a
    // context that survives (a REPL) never sees a dead frame.
    let _syntax_frames = super::syntax_frame::FormGuard::enter();
    let compiled = call_frontend(
        zio_compile.clone(),
        vec![Value::String(name.into()), Value::Vector(Arc::new(unit))],
        engine,
    )
    .map_err(|error| refront_expansion_span(error, anchor, engine));
    if let Some(request) = &pause_request {
        request.exec_gate.store(true, Ordering::Relaxed);
    }
    if at_run_boundary {
        engine.observation().set_depth_ceiling(user_depth);
    }
    let compiled = compiled?;
    // Carry the full source text as provenance: span decoding and
    // error attribution need the whole file, not just this form.
    // A registered-origin reentry (`carry_source == false`) skips
    // the copy: the text is already registered under the unit's id,
    // so `:source nil` binds no duplicate provenance and the spans
    // resolve through the existing registration.
    let Value::Map(mut module) = compiled else {
        return Err(EvalError::custom("compiler returned a non-module value"));
    };
    Arc::make_mut(&mut module).insert(
        Value::Keyword("source".into()),
        if carry_source {
            Value::String(source.into())
        } else {
            Value::Nil
        },
    );
    match execute_module(engine, &Value::Map(module)) {
        Ok(value) => Ok(value),
        Err(EvalError::Paused { state, .. }) => {
            let mut state = *state;
            Err(stamp_pause(&mut state, name, source, next_form))
        }
        Err(e) => Err(e),
    }
}

/// 0.3 L5 (audit D.1): a compile-phase error whose span points OUTSIDE the
/// source being compiled is macro-expansion machinery — the frontend's own
/// frames (defect1a: a macro arity error raised inside the bundle's apply),
/// or a macro body defined in another module (a stdlib `case` clause error
/// landing on core.zio's line). The user is looking at THIS file: rebind
/// the span to the target form, the same re-frontend rule the interpreter
/// envelope applies for implementation sources — extended here to the
/// compiled frontend's compile boundary. Spans already inside the
/// compilation keep their precise position, and a form without a span
/// keeps the original (nothing better is available).
fn refront_expansion_span(error: EvalError, form: &Value, engine: &dyn EvalEngine) -> EvalError {
    let current = super::types::active_compilation_source_id(engine.source_map());
    if let (Some(span), Some(current)) = (error.span_context().span, current)
        && span.source_id == current
    {
        return error;
    }
    let form_span = crate::syntax::SyntaxNode::from_value(form).and_then(|node| node.span);
    error.with_opt_span(form_span)
}

/// Resume a paused run (WP-06 slice 3, ADR-032): finish the captured
/// form's rest, then continue the source's remaining forms under the
/// usual per-form loading semantics. Same context, same thread, same
/// budgets — the caller (the session) enforces the state machine.
pub fn resume_source(
    ctx: &EvalContext,
    paused: crate::vm::engine::PausedRunState,
) -> Result<Value, EvalError> {
    let crate::vm::engine::PausedRunState {
        continuation,
        source_name,
        source_text,
        next_form,
    } = paused;
    let zi_read = frontend_fn(ctx, "zi-read")?;
    // Register the source text again: register always mints a fresh id,
    // so the remaining forms' spans attribute to a live entry rather than
    // guessing the paused run's id. The captured continuation keeps its
    // own (still-registered) id for its frames.
    let source_id = ctx
        .source_map()
        .register(source_name.clone(), source_text.clone());
    let _source_guard = CompilationSourceGuard::enter(ctx, source_id);
    let forms = call_frontend(
        zi_read,
        vec![
            Value::String(source_text.clone().into()),
            Value::Integer(source_id.0 as i64),
        ],
        ctx,
    )?;
    let Value::Vector(forms) = forms else {
        return Err(EvalError::custom(
            "zi-read did not return a vector of forms",
        ));
    };
    run_forms(
        ctx,
        &source_name,
        &source_text,
        &forms,
        next_form,
        Some(continuation),
        true,
        true,
    )
}

/// Compile `source` to a module artifact by calling the installed
/// frontend. The text is registered in the context's SourceMap and read
/// by the global `zi-read` — interpreted at stage 0, compiled after
/// `install_compiled_compiler` — and the resulting syntax nodes go to
/// `zio--compile` untouched. No Rust parser ever sees the target text.
pub fn compile_source(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    let _layer_reg =
        crate::zos::layer::ScopedLayerRegistry::enter(std::rc::Rc::clone(&ctx.layer_registry));
    let source_id = ctx
        .source_map()
        .register(name.to_string(), source.to_string());
    let zi_read = ctx
        .compiler_env
        .get_fn("zi-read")
        .or_else(|| ctx.compiler_env.get("zi-read"))
        .ok_or_else(|| {
            EvalError::custom("zi-read is not bound; bootstrap_compiler was not called")
        })?;
    let _source_guard = CompilationSourceGuard::enter(ctx, source_id);
    let forms = call_frontend(
        zi_read,
        vec![
            Value::String(source.into()),
            Value::Integer(source_id.0 as i64),
        ],
        ctx,
    )?;
    if !matches!(&forms, Value::Vector(_)) {
        return Err(EvalError::custom(
            "zi-read did not return a vector of forms",
        ));
    }
    let zio_compile = ctx
        .compiler_env
        .get_fn("zio--compile")
        .or_else(|| ctx.compiler_env.get("zio--compile"))
        .ok_or_else(|| {
            EvalError::custom("zio--compile is not bound; bootstrap_compiler was not called")
        })?;
    // Same frame scoping as run_forms: whole-file AOT compilation is
    // its own unit, and an aborting compile drops any half-built frame.
    let _syntax_frames = super::syntax_frame::FormGuard::enter();
    let compiled = call_frontend(zio_compile, vec![Value::String(name.into()), forms], ctx)?;
    let Value::Map(mut module) = compiled else {
        return Err(EvalError::custom("compiler returned a non-module value"));
    };
    Arc::make_mut(&mut module).insert(
        Value::Keyword("source".into()),
        Value::String(source.into()),
    );
    Ok(Value::Map(module))
}

/// Run an installed compiled module — the unit the compiler emits.
pub fn execute_module(engine: &dyn EvalEngine, module: &Value) -> Result<Value, EvalError> {
    let artifact = value_to_artifact(module)?;
    run_artifact_on_engine(engine, &artifact, engine.env())
}

/// The entry bind against an explicit environment on the engine trait
/// face — the same module-entry rule [`crate::vm::frontend::run_artifact`]
/// applies, expressed through the pub(crate) primitives the VM core
/// already exposes so the runtime reentry never needs a context
/// downcast. Callers holding `&EvalContext` coerce into `engine`.
fn run_artifact_on_engine(
    engine: &dyn EvalEngine,
    artifact: &ModuleArtifact,
    env: &Gc<crate::env::Env>,
) -> Result<Value, EvalError> {
    let _layer_reg = engine
        .layer_registry()
        .map(crate::zos::layer::ScopedLayerRegistry::enter);
    let module = Arc::new(artifact.clone());
    let entry = artifact.entry;
    let record = artifact
        .functions
        .get(entry)
        .ok_or_else(|| EvalError::custom("entry function missing"))?;
    bind_call(
        module,
        entry,
        im::Vector::new(),
        record,
        Vec::new(),
        env,
        engine,
    )
}

/// [`execute_module`] against an explicit environment — the private-env
/// face of the VM run boundary (WP-02: the compiler bundle installs
/// through the same seam). The ADR-091 root-handler assembly runs its
/// VM-only `(handler …)` unit where the bridge natives live, without
/// exposing them to the ambient env.
pub(crate) fn execute_module_in(
    ctx: &EvalContext,
    module: &Value,
    env: &Gc<crate::env::Env>,
) -> Result<Value, EvalError> {
    let artifact = value_to_artifact(module)?;
    run_artifact_in(ctx, &artifact, env)
}

/// Serialize a module value to its canonical JSON wire form.
/// Map-key kinds are preserved: keyword keys round-trip as keywords, not as
/// strings.
#[cfg(feature = "json")]
pub fn serialize_module(module: &Value) -> Result<String, EvalError> {
    let artifact = value_to_artifact(module)?;
    let wire = artifact.to_wire()?;
    serde_json::to_string(&wire).map_err(|e| EvalError::custom(format!("serialize: {e}")))
}

/// ADR-080 `--strip-doc`: remove the documentation text from a wire
/// artifact.
///
/// The documentation *slots* stay (as empty strings), so a restored
/// definition reports `:missing` (the doc was removed on purpose) and
/// never `:unknown` (there was never a doc). The symbol identity and
/// the signature are untouched.
#[cfg(feature = "json")]
pub fn strip_wire_docs(text: &str) -> Result<String, EvalError> {
    let mut wire: serde_json::Value =
        serde_json::from_str(text).map_err(|error| EvalError::custom(format!("wire: {error}")))?;
    if let Some(functions) = wire
        .get_mut("functions")
        .and_then(|value| value.as_array_mut())
    {
        for function in functions.iter_mut() {
            if let Some(record) = function.as_object_mut()
                && record.contains_key("doc")
            {
                record.insert("doc".into(), serde_json::Value::String(String::new()));
            }
        }
    }
    if let Some(docs) = wire.get_mut("docs").and_then(|value| value.as_array_mut()) {
        for doc in docs.iter_mut() {
            if let Some(record) = doc.as_object_mut()
                && record.contains_key("text")
            {
                record.insert("text".into(), serde_json::Value::String(String::new()));
            }
        }
    }
    serde_json::to_string(&wire).map_err(|error| EvalError::custom(format!("wire: {error}")))
}

/// ADR-080: serialize a module to wire JSON with `--strip-doc` applied.
#[cfg(feature = "json")]
pub fn serialize_module_with_strip_doc(module: &Value) -> Result<String, EvalError> {
    let wire = serialize_module(module)?;
    strip_wire_docs(&wire)
}

/// Reconstruct a module value from a wire JSON string. Performs bounded
/// validation: constant kind whitelist, max constant count, max code length,
/// max function count, max instruction arity. Anything malformed fails closed.
#[cfg(feature = "json")]
pub fn deserialize_module(text: &str) -> Result<Value, EvalError> {
    Ok(artifact_to_value(&deserialize_artifact(text)?))
}

/// Validate the wire module without materializing a language-level value.
#[cfg(feature = "json")]
pub fn deserialize_artifact(text: &str) -> Result<ModuleArtifact, EvalError> {
    let wire: WireModule =
        serde_json::from_str(text).map_err(|e| EvalError::custom(format!("deserialize: {e}")))?;
    ModuleArtifact::from_wire(&wire)
}

/// Serialize a module value into deterministic `ZBW1` binary bytes.
pub fn serialize_module_bin(module: &Value) -> Result<Vec<u8>, EvalError> {
    let artifact = value_to_artifact(module)?;
    artifact.to_wire_bin()
}

/// Serialize a module value directly into deterministic `ZBW2` binary bytes.
pub fn serialize_module_zbw2(module: &Value) -> Result<Vec<u8>, EvalError> {
    let artifact = value_to_artifact(module)?;
    artifact.to_wire_zbw2()
}

/// Validate a wire payload (auto-detecting `ZBW2` / `ZBW1` binary vs. legacy JSON)
/// without materializing a language-level value.
pub fn deserialize_artifact_bytes(bytes: &[u8]) -> Result<ModuleArtifact, EvalError> {
    if wire_zbw2::is_zbw2(bytes) {
        return ModuleArtifact::from_wire_zbw2(bytes);
    }
    if wire_bin::is_zbw1(bytes) {
        return ModuleArtifact::from_wire_bin(bytes);
    }
    #[cfg(feature = "json")]
    {
        let text = std::str::from_utf8(bytes)
            .map_err(|e| EvalError::custom(format!("deserialize: invalid utf-8: {e}")))?;
        deserialize_artifact(text)
    }
    #[cfg(not(feature = "json"))]
    {
        Err(EvalError::custom(
            "deserialize: legacy JSON wire requires zio-core 'json' feature; encode as ZBW1 binary",
        ))
    }
}

/// Reconstruct a module value from either `ZBW1` binary or legacy JSON wire bytes.
pub fn deserialize_module_bytes(bytes: &[u8]) -> Result<Value, EvalError> {
    Ok(artifact_to_value(&deserialize_artifact_bytes(bytes)?))
}

/// Strip documentation from wire bytes: O(1) section drop on `ZBW2` / `ZBW1`,
/// falling back to JSON stripping on legacy text wire artifacts.
pub fn strip_wire_bytes_docs(bytes: &[u8]) -> Result<Vec<u8>, EvalError> {
    if wire_zbw2::is_zbw2(bytes) {
        return wire_zbw2::strip_zbw2_docs(bytes);
    }
    if wire_bin::is_zbw1(bytes) {
        return wire_bin::strip_zbw1_docs(bytes);
    }
    #[cfg(feature = "json")]
    {
        let text = std::str::from_utf8(bytes)
            .map_err(|e| EvalError::custom(format!("wire: invalid utf-8: {e}")))?;
        strip_wire_docs(text).map(String::into_bytes)
    }
    #[cfg(not(feature = "json"))]
    {
        Err(EvalError::custom(
            "wire: legacy JSON doc stripping requires zio-core 'json' feature; encode as ZBW1 binary",
        ))
    }
}

/// Three-stage self-build of the frontend bundle. Stage 1 is the
/// interpreted frontend (stage 0) compiling the bundle; stage 2 is stage
/// 1's compiled frontend recompiling the same bundle in a fresh context;
/// stage 3 is stage 2's frontend doing the same again. Every transition
/// starts from a fresh language context, so no interpreted helper or
/// module cache from an earlier stage can survive into the next compile.
///
/// `normalized` holds each stage's canonical wire JSON; `equal` is direct
/// byte equality of all three. The `modules` vec holds the module value
/// from each stage.
pub struct SelfBuild {
    pub modules: Vec<Value>,
    pub normalized: Vec<String>,
    pub equal: bool,
}

/// A fresh context for the next self-build stage: empty module roots and
/// the caller's I/O authority. The bundle is pure source — it needs no
/// module access — so nothing ambient is invented or inherited.
pub(crate) fn self_build_context(ctx: &EvalContext) -> Result<EvalContext, EvalError> {
    crate::bootstrap::language_context_with_io(
        crate::bootstrap::ModuleRoots::empty(),
        Arc::clone(&ctx.io),
    )
}

pub fn self_build(ctx: &EvalContext) -> Result<SelfBuild, EvalError> {
    let source = compiler_source();
    // Stage 0: ensure the interpreted frontend is installed (language
    // contexts already bootstrap it; other callers get it here).
    if ctx.compiler_env.get_fn("zio--compile").is_none()
        && ctx.compiler_env.get("zio--compile").is_none()
    {
        bootstrap_compiler_stage0(ctx)?;
    }
    // Stage 1: the interpreted frontend compiles the bundle.
    let stage1 = compile_source(ctx, "compiler.zio", source)?;
    // Stage 2: fresh context, stage 1's compiled frontend installed.
    let stage2_ctx = self_build_context(ctx)?;
    install_compiled_compiler(&stage2_ctx, &stage1)?;
    let stage2 = compile_source(&stage2_ctx, "compiler.zio", source)?;
    // Stage 3: fresh context, stage 2's compiled frontend installed.
    let stage3_ctx = self_build_context(ctx)?;
    install_compiled_compiler(&stage3_ctx, &stage2)?;
    let stage3 = compile_source(&stage3_ctx, "compiler.zio", source)?;

    let norm = |m: &Value| -> Result<String, EvalError> {
        let art = value_to_artifact(m)?;
        #[cfg(feature = "json")]
        {
            let wire = art.to_wire()?;
            serde_json::to_string(&wire).map_err(|e| EvalError::custom(format!("normalize: {e}")))
        }
        #[cfg(not(feature = "json"))]
        {
            let bin = art.to_wire_bin()?;
            Ok(crate::bundle::base64_encode(&bin))
        }
    };
    let n1 = norm(&stage1)?;
    let n2 = norm(&stage2)?;
    let n3 = norm(&stage3)?;
    let equal = n1 == n2 && n2 == n3;
    Ok(SelfBuild {
        modules: vec![stage1, stage2, stage3],
        normalized: vec![n1, n2, n3],
        equal,
    })
}

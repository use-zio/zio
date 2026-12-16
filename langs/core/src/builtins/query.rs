//! Structured, read-only query service (ZIO-004; `docs/ai-language-interaction.md` §4).
//!
//! Five natives — `describe-symbol`, `help`, `apropos`, `module-exports`,
//! and `language-capabilities` — describe the current language surface
//! without executing target bindings, expanding macros, loading modules,
//! invoking getters/printers, or running examples. Metadata never proves
//! authorization; host grants are never asserted here.

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::im::{HashMap, Vector};
use crate::module::Module;
use crate::special::module_forms::{resolve_qualified, resolve_qualified_fn};
use crate::value::{NativeFn, NativeMetadata, Value};

use super::query_metadata::describe_value;
use crate::gc::Gc;
use std::sync::Arc;

fn keyword(name: &str) -> Value {
    Value::Keyword(name.into())
}

fn map_key(name: &str) -> Value {
    keyword(name)
}

/// One entry of the interpreter's named special forms, mirroring the arms
/// of `special::eval_special_form`. Query is read-only with respect to
/// `special/mod.rs`, so this duplicates the dispatcher table; keep the
/// two lists in sync. The interpreter selects these before any same-name
/// environment binding (e.g. `and`/`or`).
pub struct SpecialFormInfo {
    pub name: &'static str,
    /// The real parameter shape without the name: space-separated
    /// tokens, a trailing `?` marks an optional parameter, a trailing
    /// `...` a rest. Empty for zero-arity forms.
    pub signature: &'static str,
    /// Documentation in the `docs/libdoc-convention.md` shape: the
    /// `(name shape) — 摘要` first line, then key behavior notes.
    pub doc: &'static str,
}

pub static SPECIAL_FORMS: &[SpecialFormInfo] = &[
    SpecialFormInfo {
        name: "quote",
        signature: "form",
        doc: "(quote form) — 原样返回 form，不求值。读作 'form；恰好一个参数。",
    },
    SpecialFormInfo {
        name: "quasiquote",
        signature: "form",
        doc: "(quasiquote form) — 模板求值（读作 `form）：模板内 ,expr 求值嵌入，,@expr 求值后把列表/向量的元素展开拼接；嵌套反引号按深度配对，更深层的 , 原样重建。",
    },
    SpecialFormInfo {
        name: "unquote",
        signature: "form",
        doc: "(unquote form) — 求值 ,expr 并嵌入最近的 quasiquote 模板；在模板之外出现是类型化错误。",
    },
    SpecialFormInfo {
        name: "unquote-splicing",
        signature: "form",
        doc: "(unquote-splicing form) — 求值 ,@expr 并把其列表/向量元素展开进外围模板；模板之外或求值结果不是序列是类型化错误。",
    },
    SpecialFormInfo {
        name: "set!",
        signature: "name value",
        doc: "(set! name value) — 修改 name 在最近定义它的作用域中的绑定并返回 value；对未定义名字 set! 是类型化错误——定义用 def。",
    },
    SpecialFormInfo {
        name: "def",
        signature: "name value",
        doc: "(def name value) — 在当前作用域定义（或重定义）name 并返回 value。",
    },
    SpecialFormInfo {
        name: "defun",
        signature: "name params body...",
        doc: "(defun name params body...) — 在函数命名空间定义函数（Lisp-2，ADR-044）：头位置调用走函数槽，用 #'name 或 (function name) 读取。params 是括号参数表（ADR-096 S3）：必需模式、&optional/&rest/&key；也接受多分支形制 (defun f ((x) …) ((x y) …))（ADR-097 A1，分支内禁 &optional/&key）。",
    },
    SpecialFormInfo {
        name: "values",
        signature: "x...",
        doc: "(values x...) — Multiple Values 返回协议（ADR-050）：唯一的显式多值产生形式；(values x) ≡ x（单值快捷），(values) 零值；单值上下文取主值。values 不是一等函数值——多值传递经 multiple-value-call。",
    },
    SpecialFormInfo {
        name: "multiple-value-bind",
        signature: "(a b ...) form body...",
        doc: "(multiple-value-bind (a b ...) form body...) — 多值上下文：第 i 个名绑第 i 个值，缺值补 nil，多余丢弃；普通单值交付绑第一个名。",
    },
    SpecialFormInfo {
        name: "multiple-value-list",
        signature: "form",
        doc: "(multiple-value-list form) — 交付的全部值收集为表；零值→空表，单值→单元素表。",
    },
    SpecialFormInfo {
        name: "nth-value",
        signature: "i form",
        doc: "(nth-value i form) — 交付的第 i 个值（0 起），越界 nil。",
    },
    SpecialFormInfo {
        name: "multiple-value-call",
        signature: "f form...",
        doc: "(multiple-value-call f form...) — 各形式的值依序拼接为 f 的实参（实参数动态）；f 自身交付多值时继续拼接。",
    },
    SpecialFormInfo {
        name: "flet",
        signature: "specs body...",
        doc: "(flet specs body...) — 先建立函数槽局部绑定再求值 body，specs 形如 ((name (params) body...)...)（参数表为括号表，也可多分支）；flet 闭包捕获外层作用域，体内对兄弟或自身的头调用不在这里解析。",
    },
    SpecialFormInfo {
        name: "labels",
        signature: "specs body...",
        doc: "(labels specs body...) — 同 flet（参数表与多分支同形），但闭包捕获 labels 作用域本身，自身与互相递归的头调用在调用时经该作用域的函数槽解析。",
    },
    SpecialFormInfo {
        name: "defvar",
        signature: "name value?",
        doc: "(defvar name value?) — CL 语义：name 已绑定时保持原值且不求值 value，未绑定时绑定；value 可省略。返回 name 的当前值。",
    },
    SpecialFormInfo {
        name: "defparameter",
        signature: "name value",
        doc: "(defparameter name value) — 总是求值 value 并（重）绑定 name，返回 value。",
    },
    SpecialFormInfo {
        name: "documentation",
        signature: "x",
        doc: "(documentation x) — ADR-080 文档读取面（机制面）：x 是符号时按 Lisp-2 顺序按名读取（函数槽优先、值槽回退），是表达式时求值后从该值读取；缺失或未剥离一律返回 nil，不区分「没有」与「未知」。读取文档不执行目标函数、宏、getter 或 printer。",
    },
    SpecialFormInfo {
        name: "set-documentation",
        signature: "x doc",
        doc: "(set-documentation x doc) — ADR-080 文档写入面（机制面）：doc 求值后必须是字符串，x 的寻址规则同 documentation（符号按名、表达式取值）；值自身带 doc 槽时（函数、宏、泛型函数、类）文档落在值上，否则落在绑定的旁表。返回写入的字符串。",
    },
    SpecialFormInfo {
        name: "defconstant",
        signature: "name value",
        doc: "(defconstant name value) — 绑定按约定不可变的全局 name；与既有不同值的重定义是类型化拒绝，相同值幂等返回。",
    },
    SpecialFormInfo {
        name: "function",
        signature: "x",
        doc: "(function x) — 函数命名空间读取（读作 #'x）：按函数槽链、值槽回退、限定模块、引擎根的顺序解析；x 为 (fn …) 形式时求值该函数。所有未命中读作 symbol not found。",
    },
    SpecialFormInfo {
        name: "if",
        signature: "condition then else?",
        doc: "(if condition then else?) — 条件分支：condition 非 nil/false 时求值 then，否则求值 else（省略时返回 nil）；分支在尾位置。",
    },
    SpecialFormInfo {
        name: "do",
        signature: "body...",
        doc: "(do body...) — 顺序求值 body，返回最后一个表达式的值；空体返回 nil。",
    },
    SpecialFormInfo {
        name: "fn",
        signature: "params body...",
        doc: "(fn params body...) — 匿名函数：params 是括号参数表（ADR-096 S3，支持 &optional/&rest/&key 与解构）；也接受多分支形制 (fn (() …) ((x) …))（ADR-097 A1）；空体返回 nil。",
    },
    SpecialFormInfo {
        name: "let",
        signature: "bindings body...",
        doc: "(let bindings body...) — 词法绑定并求值 body：bindings 是成对绑定 ((name init) ...)（ADR-096 S5），所有 init 在外层环境求值、绑定同时建立（并行）；支持解构模式；body 非空。",
    },
    SpecialFormInfo {
        name: "let*",
        signature: "bindings body...",
        doc: "(let* bindings body...) — 同 let 的成对绑定形状，但顺序建立：每个 init 看见在它之前的绑定。",
    },
    SpecialFormInfo {
        name: "loop",
        signature: "bindings body",
        doc: "(loop bindings body) — 以成对绑定 ((name init) ...) 的初值迭代，body 必须是单个表达式；体内 (recur new-args...) 用新值重绑参数继续循环。",
    },
    SpecialFormInfo {
        name: "recur",
        signature: "args...",
        doc: "(recur args...) — 重绑定最近的 loop 或函数参数并继续迭代；只在尾位置合法，非尾位置是错误。",
    },
    SpecialFormInfo {
        name: "defmacro",
        signature: "name params body...",
        doc: "(defmacro name params body...) — 定义编译期宏并返回宏值；按 ADR-044 双装到函数槽与值槽；params 为 (syntax-rules …) 时按规则宏处理。",
    },
    SpecialFormInfo {
        name: "defsyntax",
        signature: "name literals clause...",
        doc: "(defsyntax name literals clause...) — 定义卫生规则宏（ADR-061）：头是保留字，普通宏不能展开它。每个 clause 形如 (pattern template)，按调用点形状匹配后以 template 展开；自由标识符按定义处环境解析（定义处卫生），literals 是字面符号表（通常为空 ()）。参见 zio/shape/cl 的 dolist。",
    },
    SpecialFormInfo {
        name: "and",
        signature: "exprs...",
        doc: "(and exprs...) — 短路合取：遇到假值（nil/false）立即返回它；全部为真返回最后一个表达式的值；(and) 为 true。只有最后一个表达式在尾位置。",
    },
    SpecialFormInfo {
        name: "or",
        signature: "exprs...",
        doc: "(or exprs...) — 短路析取：遇到真值立即返回它；全部为假返回 nil；(or) 为 nil。只有最后一个表达式在尾位置。",
    },
    SpecialFormInfo {
        name: "cond",
        signature: "clauses...",
        doc: "(cond clauses...) — 逐子句 (test body...) 求值 test，为真则求值其 body 并返回最后一个值；else 子句无条件命中；无命中返回 nil；空子句是错误。",
    },
    SpecialFormInfo {
        name: "module",
        signature: "name export-clause? body...",
        doc: "(module name (require …)? (export …)?) — ADR-098 唯一模块头：可导入源文件的第一形式必须且只能是这一个字面头，其后同级顶层 form 直到 EOF 是模块体；name 是 `/` 路径（`app/server`）；require/export 子句按需出现；包裹式、第二头、嵌套与宏生成头一律拒绝。",
    },
    SpecialFormInfo {
        name: "require",
        signature: "name options...",
        doc: "(require name options...) — 只在模块头声明依赖（ADR-098）；脚本/REPL 顶层 require 合法但不构成模块。:as alias 建立前缀别名，:refer [syms] 选择性导入；也接受 '[name :as a :refer [x]] 规格糖；导入与既有 owned 绑定冲突是类型化错误。",
    },
    SpecialFormInfo {
        name: "export",
        signature: "names...",
        doc: "(export names...) — 只在模块头声明导出面（ADR-098），默认私有，只导出自有绑定；也接受列表/向量形状 (export [a b])。",
    },
    SpecialFormInfo {
        name: "reexport",
        signature: "[path [name ...]]",
        doc: "(reexport [path [name ...]]) — 只在模块头声明再导出（R-MOD-13／ADR-098）：转发依赖模块的导出或其中指定名字；出现在模块体或表达式里是类型化 `invalid-form` 拒绝。",
    },
    SpecialFormInfo {
        name: "defclass",
        signature: "name superclass? slots",
        doc: "(defclass name superclass? slots) — 定义 ZOS 类：superclass 是符号、nil 或父类列表；slots 形如 ((slot :initarg k :accessor acc)...)；类经 C3 线性化并以类实例形式绑定到 name。",
    },
    SpecialFormInfo {
        name: "update-class",
        signature: "name supers slots migrations",
        doc: "(update-class name supers slots migrations) — ADR-068 事务式类重定义：supers 是父类名列表、slots 是槽定义列表、migrations 是「槽名 → 迁移函数」的映射（迁移函数形如 (fn (old) new-value)，old 是旧实例的槽位 keyword Map）；与已提交版本求差后，不兼容变更缺迁移函数即事务拒绝、旧版本原样生效，提交原子切换版本指针；既有实例在首次触达时惰性迁移，在途调用按解析时的版本钉帧。",
    },
    SpecialFormInfo {
        name: "defgeneric",
        signature: "name lambda-list",
        doc: "(defgeneric name lambda-list) — 声明泛型函数（lambda-list 形如 (x y)），绑定到值命名空间并返回 nil。",
    },
    SpecialFormInfo {
        name: "defmethod",
        signature: "name qualifier? specializers body...",
        doc: "(defmethod name qualifier? specializers body...) — 向泛型函数添加方法：qualifier 为 :before/:after/:around（省略即主方法）；specializers 形如 (x (y TypeName))，裸符号为 T 特化；泛型未找到是错误。",
    },
    SpecialFormInfo {
        name: "deflayer",
        signature: "name superlayers?",
        doc: "(deflayer name superlayers?) — ADR-089 决定 2 轨道 B 动态 Layer 面：声明一等层并绑定到值命名空间（层按名引用，不可调用）；superlayers 是父层名列表，在声明时解析；同名重定义铸出新的层身份——方法挂在身份上，从不挂在名字上。",
    },
    SpecialFormInfo {
        name: "with-layers",
        signature: "layers body...",
        doc: "(with-layers layers body...) — ADR-089 决定 2 轨道 B：在 body 的动态范围内激活 layers（层列表按源序求值，每个元素必须是层值；后列优先，等价于嵌套）；离开该形式（含错误传播与 restart 转移）时层帧全部弹出。",
    },
    SpecialFormInfo {
        name: "without-layers",
        signature: "layers body...",
        doc: "(without-layers layers body...) — ADR-089 决定 2 轨道 B：在 body 的动态范围内把 layers 从继承链中屏蔽（等价的 (without-layers :all body...) 屏蔽一切外链继承层，内部新激活的层仍叠在清空后的基座上）；离开该形式时屏蔽帧还原。",
    },
    SpecialFormInfo {
        name: "call-next-method",
        signature: "",
        doc: "(call-next-method) — 在方法体内调用方法组合链的下一个方法；链上没有下一个方法或不在方法体内是错误。",
    },
    SpecialFormInfo {
        name: "defpackage",
        signature: "name options...",
        doc: "(defpackage name options...) — 创建或更新一等符号包：:use [pkgs] 引用已注册包（目标缺失是错误），:export [syms] 先 intern 再导出；重声明换新身份并保留 interned 符号，返回包值。",
    },
    SpecialFormInfo {
        name: "try",
        signature: "body catch-clauses... [finally-clause]",
        doc: "(try body catch-clauses... (finally cleanup...)) — 求值 body 并捕获其错误：(catch type handler...) 按 any/error/symbol-not-found/type-error/wrong-arg-count/division-by-zero 匹配；(catch type e handler...) 同时把错误对象 map（:type/:message）绑定到 e，*error* 始终携带消息字符串；至多一个尾随 (finally cleanup...) 在每次退出时恰好运行一次清理——先匹配 catch，再跑 finally；未捕获错误先跑清理再按原错误传播，清理自身失败以原错误为首合并报告；restart 转移不被旧式 catch 截获。",
    },
    SpecialFormInfo {
        name: "with-handlers",
        signature: "clauses body...",
        doc: "(with-handlers clauses body...) — 为 body 动态绑定条件处理器（clauses 形如 ((name handler-fn)...)，handler-fn 在入口求值）；信号在信号点按最内先匹配；处理器正常返回表示放弃，条件继续向上传播。",
    },
    SpecialFormInfo {
        name: "restart-case",
        signature: "body clauses...",
        doc: "(restart-case body clauses...) — 为 body 的动态范围绑定 restart（clauses 形如 (name (params...) body2...)，固定 arity，不允许 &rest）；invoke-restart 传参调用，restart 体在绑定的词法环境中运行，其值替换 body 的值。",
    },
    SpecialFormInfo {
        name: "invoke-restart",
        signature: "name args...",
        doc: "(invoke-restart name args...) — 把控制转移到最近的同名动态 restart；参数 arity 由绑定子句强制，不匹配是错误。",
    },
    SpecialFormInfo {
        name: "find-restart",
        signature: "name",
        doc: "(find-restart name) — 返回当前作用域内名为 name 的 restart 函数值；不存在则 nil。",
    },
    SpecialFormInfo {
        name: "unwind-protect",
        signature: "body cleanup...",
        doc: "(unwind-protect body cleanup...) — body 以任何方向退出（正常返回、条件传播、restart 转移）都运行 cleanup 形式；cleanup 失败在原退出原因之后报告，不替换它。",
    },
    SpecialFormInfo {
        name: "condition?",
        signature: "x",
        doc: "(condition? x) — 求值 x，是条件值时为 true（contract §2）。",
    },
    SpecialFormInfo {
        name: "signal-condition!",
        signature: "name payload...",
        doc: "(signal-condition! name payload...) — 以符号 name 与 payload 值发出条件；处理链在信号点按最内先匹配，未被处理则以未捕获条件报告。",
    },
    SpecialFormInfo {
        name: "error!",
        signature: "name payload...",
        doc: "(error! name payload...) — 发出标记为错误的条件；本切片内与 signal-condition! 走同一信号路径，处理与未捕获报告一致。",
    },
    SpecialFormInfo {
        name: "call-cc",
        signature: "f",
        doc: "(call-cc f) — 捕获当前续延并调用 f（WP-06，ADR-021）；仅指令 VM 支持，AST 求值器是 stage-0 机制，遇到它给出类型化错误。",
    },
    SpecialFormInfo {
        name: "dynamic-wind",
        signature: "before thunk after",
        doc: "(dynamic-wind before thunk after) — 进入 thunk 前调用 before，以任何方式退出后调用 after；逃逸展开与续延重入都按 extent 处理（WP-06）。仅指令 VM 支持，AST 求值器拒绝。",
    },
    SpecialFormInfo {
        name: "%with-extent",
        signature: "options body...",
        doc: "(%with-extent {:cleanup :once|:each-exit :reentry :allow|:deny :before f :after f} body...) — VM extent 原语（ADR-088 §5.1，ADR-091 §2.3）：选项表为字面 map，:before/:after 是运行期函数；:once 的退出钩子按共享释放令牌至多一次，:deny 在释放后拒绝续体重入（continuation-reentered-released-resource），:each-exit×:deny 在安装前被拒（invalid-extent-option-combination）。仅指令 VM 支持，AST 求值器拒绝。",
    },
    SpecialFormInfo {
        name: "perform",
        signature: "op args...",
        doc: "(perform op args...) — 执行受控效果 op，由最近的 handle 作用域处理（ADR-043 S1）；仅指令 VM 支持，AST 求值器拒绝。",
    },
    SpecialFormInfo {
        name: "handle",
        signature: "body clauses...",
        doc: "(handle body clauses...) — 效果处理作用域（ADR-043 S1）：clauses 把 op 符号映射到子句闭包，闭包收到模式参数与 resume 续延；perform 捕获的受限续延到此边界为止。支持 ADR-088 §1 新子句形 (op-expr params body...) 与 &result/&else 元子句（&else 至多一次，未命中操作兜底并收到 (op args) 两项）。仅指令 VM 支持，AST 求值器拒绝。",
    },
    SpecialFormInfo {
        name: "handler",
        signature: "clauses...",
        doc: "(handler clause...) — 构造一等处理器值（ADR-088 §1）：构造时依书写序在构造点词法环境求值各 op-expr 一次，记录子句闭包；结果为单 thunk 闭包，(with-handler h thunk) 或 (call h thunk) 安装并调用，可复用。子句形如 (op-expr params body...)，局部函数槽 resume 恢复，#'resume 取一等续体句柄；&result/&else 元子句与 (handle ...) 共用同一子句面与分派语义。仅指令 VM 支持，AST 求值器拒绝。",
    },
    SpecialFormInfo {
        name: "defassembly",
        signature: "name clauses...",
        doc: "(defassembly name clauses...) — ADR-089 §2.3 装配单元声明（编译面机制面，不是一般用户特性）：name 是符号，clauses 是 (:syntax …)／(:tags …)／(:layers …)／(:handlers …) 子句，每个子句至多一次；tag 处理器在定义单元捕获、层与一等 handler 在定义作用域求值一次，离开装配体即还原。声明单元是带身份的不可伪造对象。",
    },
    SpecialFormInfo {
        name: "zio--assembly-frame",
        signature: "assemblies body...",
        doc: "(zio--assembly-frame assemblies body...) — ADR-089 §2.3 内部帧头（编译面机制面）：由 stdlib with-assembly 宏展开生成，程序不直接书写；它在同一词法与动态作用域内按序装入 assemblies 的各条轨道（tag 展开、动态层、一等 handler），离开即卸载并还原词法语法。仅指令 VM 支持，AST 求值器拒绝。",
    },
];

fn is_special_form(name: &str) -> bool {
    SPECIAL_FORMS.iter().any(|info| info.name == name)
}

fn special_form_info(name: &str) -> Option<&'static SpecialFormInfo> {
    SPECIAL_FORMS.iter().find(|info| info.name == name)
}

// ── Field assembly ─────────────────────────────────────────────────

fn base_fields(
    id: String,
    name: String,
    module: Option<String>,
    status: &str,
) -> HashMap<Value, Value> {
    let mut map = HashMap::new();
    map.insert(map_key("schema-version"), Value::Integer(1));
    map.insert(
        map_key("runtime-version"),
        Value::String(env!("CARGO_PKG_VERSION").to_string()),
    );
    map.insert(map_key("status"), keyword(status));
    map.insert(map_key("id"), Value::String(id));
    map.insert(map_key("name"), Value::String(name));
    map.insert(
        map_key("module"),
        module.map(Value::String).unwrap_or(Value::Nil),
    );
    // Independent module version, effects, and requirement claims have no
    // trusted source yet: nil means unknown, never "no effects/permissions".
    map.insert(map_key("module-version"), Value::Nil);
    map.insert(map_key("effects"), Value::Nil);
    map.insert(map_key("requires"), Value::Nil);
    map
}

/// Explicit unknown state for the `describe_value`-owned fields, used by
/// descriptions that have no runtime value behind them (special forms,
/// missing names, unloaded modules). Unknown signatures stay nil and are
/// never conflated with a zero-arity signature.
fn unknown_common() -> HashMap<Value, Value> {
    let mut map = HashMap::new();
    map.insert(map_key("kind"), keyword("unknown"));
    map.insert(map_key("origin"), keyword("unknown"));
    map.insert(map_key("params"), Value::Nil);
    map.insert(map_key("rest"), Value::Nil);
    map.insert(map_key("doc"), Value::Nil);
    map.insert(map_key("documentation"), keyword("unknown"));
    map.insert(map_key("doc-format"), Value::Nil);
    map.insert(map_key("source"), Value::Nil);
    map.insert(map_key("examples"), Value::Vector(Arc::new(Vector::new())));
    map
}

fn merge_into(target: &mut HashMap<Value, Value>, extra: HashMap<Value, Value>) {
    for (key, value) in extra {
        target.insert(key, value);
    }
}

fn binding_description(
    engine: &dyn EvalEngine,
    name: &str,
    module: Option<&str>,
    value: &Value,
) -> Result<HashMap<Value, Value>, EvalError> {
    let mut map = base_fields(
        format!("binding:{name}"),
        name.to_string(),
        module.map(str::to_string),
        "found",
    );
    merge_into(&mut map, describe_value(value, engine)?);
    Ok(map)
}

fn special_form_description(name: &str) -> HashMap<Value, Value> {
    let mut map = base_fields(format!("special:{name}"), name.to_string(), None, "found");
    let mut common = unknown_common();
    common.insert(map_key("kind"), keyword("special-form"));
    common.insert(map_key("origin"), keyword("interpreter"));
    // The table carries the real parameter shape and convention-format
    // documentation; a special form is therefore always `available`, never
    // silently unknown.
    if let Some(info) = special_form_info(name) {
        common.insert(
            map_key("params"),
            Value::Vector(Arc::new(
                info.signature
                    .split_whitespace()
                    .map(|token| Value::String(token.to_string()))
                    .collect(),
            )),
        );
        common.insert(map_key("doc"), Value::String(info.doc.to_string()));
        common.insert(map_key("documentation"), keyword("available"));
        common.insert(map_key("category"), Value::String("special-form".into()));
    }
    merge_into(&mut map, common);
    map
}

fn not_found_description(name: &str) -> HashMap<Value, Value> {
    let mut map = base_fields(
        format!("not-found:{name}"),
        name.to_string(),
        None,
        "not-found",
    );
    merge_into(&mut map, unknown_common());
    map
}

fn module_common_fields(parts: &[String], status: &str) -> HashMap<Value, Value> {
    let display = parts.join(".");
    let mut map = base_fields(format!("module:{display}"), display, None, status);
    let mut common = unknown_common();
    common.insert(map_key("kind"), keyword("module"));
    common.insert(map_key("origin"), keyword("module"));
    merge_into(&mut map, common);
    map
}

fn unloaded_module_description(parts: &[String]) -> HashMap<Value, Value> {
    let mut map = module_common_fields(parts, "not-loaded");
    map.insert(map_key("exports"), Value::Vector(Arc::new(Vector::new())));
    map
}

fn module_description(
    engine: &dyn EvalEngine,
    module: &Module,
) -> Result<HashMap<Value, Value>, EvalError> {
    let display = module.display_name();
    let mut map = module_common_fields(&module.name, "found");
    let mut exports: Vec<(String, Value)> = Vec::new();
    // Only owned, explicitly exported bindings are ever listed.
    for export in &module.exports {
        if let Some(value) = module.exported(export) {
            let qualified = format!("{display}/{export}");
            exports.push((
                export.clone(),
                Value::Map(binding_description(
                    engine,
                    &qualified,
                    Some(&display),
                    &value,
                )?),
            ));
        }
    }
    exports.sort_by(|a, b| a.0.cmp(&b.0));
    let export_values: Vector<Value> = exports.into_iter().map(|(_, value)| value).collect();
    map.insert(map_key("exports"), Value::Vector(Arc::new(export_values)));
    Ok(map)
}

// ── Name resolution ────────────────────────────────────────────────

fn describe_named(engine: &dyn EvalEngine, name: &str) -> Result<HashMap<Value, Value>, EvalError> {
    // The interpreter dispatches special forms before environment lookup;
    // queries must agree with that precedence.
    if is_special_form(name) {
        return Ok(special_form_description(name));
    }
    // ADR-044 Lisp-2: `defun` installs into the function slot, so a
    // value-slot lookup alone misses the whole stdlib surface. The
    // callable head order matches the interpreter's `lookup-callable`:
    // function slot first, then the value fallback.
    if let Some(value) = engine.env().get_fn(name).or_else(|| engine.env().get(name)) {
        return binding_description(engine, name, None, &value);
    }
    // Qualified `module/name` resolves only explicit exports of an
    // already-loaded module; this never triggers a load.
    if let Some(value) =
        resolve_qualified_fn(engine, name).or_else(|| resolve_qualified(engine, name))
    {
        let module_ns = name
            .rsplit_once('/')
            .map(|(ns, _)| ns.split('.').collect::<Vec<_>>().join("."))
            .unwrap_or_default();
        return binding_description(engine, name, Some(&module_ns), &value);
    }
    Ok(not_found_description(name))
}

/// R-MOD-13 v1: a `/`-path and a dotted name are the same module
/// identity, so the query service splits through the module resolver's
/// own `module_path_segments` — `:loadmod/helper` and `:loadmod.helper`
/// address the same module.
fn module_parts_from(name: &str) -> Result<Vec<String>, EvalError> {
    if name.is_empty() {
        return Err(EvalError::invalid_form("module name cannot be empty"));
    }
    Ok(crate::module::module_path_segments(name))
}

fn module_parts(arg: &Value) -> Result<Vec<String>, EvalError> {
    let name = match arg {
        Value::Keyword(s) | Value::Symbol(s) | Value::String(s) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "module name (keyword, symbol, or string)",
                other.value_type(),
            ));
        }
    };
    module_parts_from(&name)
}

/// Common argument handling for `describe-symbol` and `help`: a
/// keyword selects the module namespace, a symbol or string the root
/// environment (qualified names resolve against loaded module exports).
fn describe_arg(engine: &dyn EvalEngine, arg: &Value) -> Result<HashMap<Value, Value>, EvalError> {
    match arg {
        Value::Keyword(name) => {
            let parts = module_parts_from(name)?;
            match engine.find_module(&parts) {
                Some(module) => module_description(engine, &module),
                None => Ok(unloaded_module_description(&parts)),
            }
        }
        Value::Symbol(name) | Value::String(name) => describe_named(engine, name),
        other => Err(EvalError::type_error(
            "symbol, string, or keyword",
            other.value_type(),
        )),
    }
}

// ── Help rendering ─────────────────────────────────────────────────

/// Render scalars from a description map only. Unknown or exotic values
/// never fall through to arbitrary `Display`/`Debug` previews of the
/// target value.
fn render_scalar(value: &Value) -> String {
    match value {
        Value::Nil => "nil".to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Integer(n) => n.to_string(),
        Value::Float(f) => f.to_string(),
        Value::String(s) => s.clone(),
        Value::Symbol(s) => s.clone(),
        Value::Keyword(k) => format!(":{k}"),
        Value::Char(c) => c.to_string(),
        Value::Vector(items) => items
            .iter()
            .map(render_scalar)
            .collect::<Vec<_>>()
            .join(", "),
        Value::List(items, _) => format!(
            "({})",
            items
                .iter()
                .map(render_scalar)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Map(map) => render_map(map),
        other => format!("<{}>", other.value_type()),
    }
}

fn render_map(map: &HashMap<Value, Value>) -> String {
    let mut keys: Vec<Value> = map.keys().cloned().collect();
    keys.sort_by_cached_key(render_scalar);
    keys.iter()
        .map(|key| {
            format!(
                "{}={}",
                render_scalar(key),
                render_scalar(map.get(key).unwrap_or(&Value::Nil))
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn description_field<'a>(map: &'a HashMap<Value, Value>, key: &str) -> &'a Value {
    map.get(&map_key(key)).unwrap_or(&Value::Nil)
}

/// The callable's signature from the actual params/rest; unknown stays
/// visibly unknown instead of pretending to be zero-arity.
fn render_signature(description: &HashMap<Value, Value>) -> String {
    let name = render_scalar(description_field(description, "name"));
    match description_field(description, "params") {
        Value::Vector(params) => {
            let mut parts: Vec<String> = params.iter().map(render_scalar).collect();
            if let Value::String(rest) = description_field(description, "rest") {
                parts.push("&".to_string());
                parts.push(rest.clone());
            }
            if parts.is_empty() {
                format!("({name})")
            } else {
                format!("({} {})", name, parts.join(" "))
            }
        }
        _ => format!("({name} …)"),
    }
}

/// Human-readable lines from the same description map a client reads,
/// rendered through the host I/O; never through the target's printer.
fn render_description(description: &HashMap<Value, Value>) -> Vec<String> {
    let mut lines = Vec::new();
    for key in ["name", "status", "kind", "module", "origin"] {
        let value = render_scalar(description_field(description, key));
        lines.push(format!("{key}: {value}"));
    }

    // Category tags the registration domain; the line is optional because
    // an untagged site ("" sentinel) must not pretend to have one.
    if let Value::String(category) = description_field(description, "category")
        && !category.is_empty()
    {
        lines.push(format!("category: {category}"));
    }

    lines.push(format!("signature: {}", render_signature(description)));

    match description_field(description, "doc") {
        Value::String(text) if !text.is_empty() => {
            lines.push("doc:".to_string());
            for line in text.lines() {
                lines.push(format!("  {line}"));
            }
        }
        _ => lines.push("doc: nil".to_string()),
    }
    lines.push(format!(
        "documentation: {}",
        render_scalar(description_field(description, "documentation"))
    ));

    match description_field(description, "source") {
        Value::Map(source) if !source.is_empty() => {
            lines.push(format!("source: {}", render_map(source)));
        }
        Value::Nil => lines.push("source: nil".to_string()),
        _ => lines.push("source: <unavailable>".to_string()),
    }

    match description_field(description, "examples") {
        Value::Vector(examples) if !examples.is_empty() => {
            lines.push("examples:".to_string());
            for example in examples.iter() {
                if let Value::Map(example_map) = example
                    && let Value::String(text) = description_field(example_map, "text")
                {
                    lines.push(format!("  {text}"));
                }
            }
        }
        _ => lines.push("examples: []".to_string()),
    }

    for key in [
        "effects",
        "requires",
        "module-version",
        "id",
        "schema-version",
        "runtime-version",
    ] {
        lines.push(format!(
            "{key}: {}",
            render_scalar(description_field(description, key))
        ));
    }
    lines
}

// ── Native bindings ────────────────────────────────────────────────

/// `(describe-symbol name)` → description map.
fn describe_symbol_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(Value::Map(describe_arg(engine, &args[0])?))
}

/// `(help name)` → renders the same description through the host I/O,
/// returns nil. No bespoke REPL/CLI branch.
fn help_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let description = describe_arg(engine, &args[0])?;
    let io = engine.io();
    for line in render_description(&description) {
        io.println(&line)?;
    }
    Ok(Value::Nil)
}

/// `(doc name)` → print the symbol's documentation through the host I/O
/// and return nil. Natives, user functions, macros and special forms are
/// all queryable; the doc field wins, and without one the output says so
/// explicitly (`documentation: missing` / `unknown`) instead of guessing.
fn doc_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let description = describe_arg(engine, &args[0])?;
    let io = engine.io();
    match description_field(&description, "doc") {
        Value::String(text) if !text.is_empty() => {
            for line in text.lines() {
                io.println(line)?;
            }
            if let Value::Vector(examples) = description_field(&description, "examples") {
                for example in examples.iter() {
                    if let Value::Map(example_map) = example
                        && let Value::String(text) = description_field(example_map, "text")
                    {
                        io.println("")?;
                        for line in text.lines() {
                            io.println(line)?;
                        }
                    }
                }
            }
        }
        _ => {
            io.println(&render_signature(&description))?;
            io.println(&format!(
                "documentation: {}",
                render_scalar(description_field(&description, "documentation"))
            ))?;
        }
    }
    Ok(Value::Nil)
}

fn parse_apropos_numeric(value: &Value, what: &str) -> Result<i64, EvalError> {
    match value {
        Value::Integer(n) => Ok(*n),
        other => Err(EvalError::type_error(
            "integer",
            format!("{what}: {}", other.value_type()),
        )),
    }
}

/// `(apropos needle [offset limit])` → `{:items [...] :offset N :next-offset N|nil
/// :schema-version 1 :runtime-version V}`, deterministic name order.
fn apropos_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() || args.len() > 3 {
        return Err(EvalError::wrong_arg_count_range(1, 3, args.len()));
    }
    let needle = match &args[0] {
        Value::String(s) => s.to_ascii_lowercase(),
        other => {
            return Err(EvalError::type_error("string", other.value_type()));
        }
    };
    let offset_raw = if args.len() >= 2 {
        parse_apropos_numeric(&args[1], "offset")?
    } else {
        0
    };
    if offset_raw < 0 {
        return Err(EvalError::invalid_form(
            "offset must be a non-negative integer",
        ));
    }
    let limit_raw = if args.len() >= 3 {
        parse_apropos_numeric(&args[2], "limit")?
    } else {
        20
    };
    if !(1..=100).contains(&limit_raw) {
        return Err(EvalError::invalid_form("limit must be between 1 and 100"));
    }
    let offset = offset_raw as usize;
    let limit = limit_raw as usize;

    // ponytail: scan live bindings/source docs per query; index immutable
    // source revisions if large sessions make discovery measurably slow.
    // Root-visible bindings: the closest scope wins for a repeated name.
    let mut by_name: std::collections::HashMap<String, HashMap<Value, Value>> =
        std::collections::HashMap::new();
    let mut scope = Some(engine.env().clone());
    while let Some(current) = scope {
        for (name, value) in current.owned_bindings() {
            // Env does not carry name/docs shifts; never freeze a stale
            // lookup here — every entry is re-described from the live value
            // at query time.
            let unique = by_name.get(&name);
            if unique.is_none() {
                let description = binding_description(engine, &name, None, &value)?;
                by_name.insert(name.clone(), description);
            }
        }
        scope = current.parent();
    }
    // Special forms take precedence over same-name bindings, matching the
    // interpreter; they overwrite the environment entry.
    for info in SPECIAL_FORMS {
        by_name.insert(info.name.to_string(), special_form_description(info.name));
    }

    // Case-insensitive ASCII match on name or existing documentation. A
    // binding whose stale doc disappeared with its redefinition no longer
    // matches (the description above is computed from the live value).
    let mut matched: Vec<(String, HashMap<Value, Value>)> = Vec::new();
    for (name, description) in by_name {
        let doc_matched = match description_field(&description, "doc") {
            Value::String(doc) => doc.to_ascii_lowercase().contains(&needle),
            _ => false,
        };
        if name.to_ascii_lowercase().contains(&needle) || doc_matched {
            matched.push((name, description));
        }
    }
    matched.sort_by(|a, b| a.0.cmp(&b.0));

    let total = matched.len();
    let items: Vector<Value> = matched
        .iter()
        .skip(offset)
        .take(limit)
        .map(|(_, description)| Value::Map(description.clone()))
        .collect();
    let next_offset = if offset.saturating_add(limit) < total {
        Some(Value::Integer((offset + limit) as i64))
    } else {
        None
    };

    let mut result = HashMap::new();
    result.insert(map_key("items"), Value::Vector(Arc::new(items)));
    result.insert(map_key("offset"), Value::Integer(offset as i64));
    result.insert(map_key("next-offset"), next_offset.unwrap_or(Value::Nil));
    result.insert(map_key("schema-version"), Value::Integer(1));
    result.insert(
        map_key("runtime-version"),
        Value::String(env!("CARGO_PKG_VERSION").to_string()),
    );
    Ok(Value::Map(result))
}

/// `(module-exports name)` → module description plus name-sorted
/// `:exports`; never auto-loads, never lists non-owned bindings.
fn module_exports_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let parts = module_parts(&args[0])?;
    Ok(match engine.find_module(&parts) {
        Some(module) => Value::Map(module_description(engine, &module)?),
        None => Value::Map(unloaded_module_description(&parts)),
    })
}

/// `(language-capabilities)` → capability map; host I/O grants, pause,
/// and GC are never asserted here.
fn language_capabilities_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if !args.is_empty() {
        return Err(EvalError::wrong_arg_count(0, args.len()));
    }
    let mut map = HashMap::new();
    map.insert(map_key("schema-version"), Value::Integer(2));
    map.insert(
        map_key("runtime-version"),
        Value::String(env!("CARGO_PKG_VERSION").to_string()),
    );
    let target = if cfg!(target_arch = "wasm32") {
        "wasm"
    } else {
        "native"
    };
    map.insert(map_key("target"), Value::String(target.to_string()));
    map.insert(map_key("structured-query"), Value::Boolean(true));
    // The local query service is available; remote restart of a paused
    // run is not shipped and must not be claimed.
    map.insert(map_key("remote-restart"), Value::Boolean(false));
    // Engines report live truth: an entry symbol exists in the root
    // environment only when the embedding process registered that engine
    // (registration is at install time; the engine itself is constructed
    // on first use). Presence never asserts authorization — an installed
    // engine without a granted capability still refuses.
    let env = _engine.env();
    let engine_present = |name: &str| Value::Boolean(env.get_fn(name).is_some());
    let mut engines = HashMap::new();
    engines.insert(map_key("js"), engine_present("js/new"));
    engines.insert(map_key("py"), engine_present("py/start"));
    engines.insert(map_key("host"), engine_present("host/http-request"));
    map.insert(map_key("engines"), Value::Map(engines));
    Ok(Value::Map(map))
}

// ── Registration ───────────────────────────────────────────────────

static DESCRIBE_SYMBOL_META: NativeMetadata = NativeMetadata {
    params: &["name"],
    rest: None,
    category: "query",
    doc: "(describe-symbol name) — 返回 root 可见绑定或已加载模块的结构化描述 map。
symbol/string 寻址 root 环境；限定名 module/name 只解析已加载模块的显式导出；keyword 寻址模块命名空间且不触发加载。查询不执行目标、不展开宏、不运行示例。
  (describe-symbol 'abs)
  ;; => {:name \"abs\" :kind :native :documentation :available …}",
};

static HELP_META: NativeMetadata = NativeMetadata {
    params: &["name"],
    rest: None,
    category: "query",
    doc: "(help name) — 通过宿主 I/O 渲染符号或模块的人类可读描述并返回 nil。
脚本与 REPL 共享这条路径；描述由同一份元数据渲染，目标值的 printer 永不被调用。
  (help 'abs)
  ;; => nil（描述文本写入宿主输出）",
};

static DOC_META: NativeMetadata = NativeMetadata {
    params: &["name"],
    rest: None,
    category: "query",
    doc: "(doc name) — 打印符号的文档（doc 正文与示例）并返回 nil。
native、用户函数、宏与特殊形式均可查；doc 字段优先，没有时输出 documentation: :missing/:unknown，不猜测。与 help 并列注册，输出更紧凑。
  (doc 'abs)
  ;; => nil（(abs x) 的文档文本写入宿主输出）",
};

static APROPOS_META: NativeMetadata = NativeMetadata {
    params: &["needle"],
    rest: Some("options"),
    category: "query",
    doc: "(apropos needle options...) — 大小写不敏感地按名字或文档子串搜索 root 可见名字，返回 {:items ... :offset ... :next-offset ...}，按名字排序。
可选 offset（默认 0）与 limit（默认 20，1..=100）分页；特殊形式与解释器一致地优先于同名绑定；扫描的是活绑定，重定义后的陈旧文档不再匹配。
  (count (get (apropos \"bit-\" 0 100) :items))
  ;; => 6",
};

static MODULE_EXPORTS_META: NativeMetadata = NativeMetadata {
    params: &["name"],
    rest: None,
    category: "query",
    doc: "(module-exports name) — 返回模块描述与按名字排序的 :exports 向量，只列 owned 且显式导出的绑定。
绝不自动加载模块。
  (get (module-exports :unloaded.demo) :status)
  ;; => :not-loaded",
};

static LANGUAGE_CAPABILITIES_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: None,
    category: "query",
    doc: "(language-capabilities) — 返回当前运行时声明的能力：schema/runtime 版本、编译目标、结构化查询可用性、remote-restart: false 与 :engines 探测表（schema 2）。
:engines 按 js/py/host 三族报告对应入口符号是否已在当前 root 注册——注册即安装、引擎本体首次使用才构建；presence 不等于授权，未授予能力的引擎照样拒绝。宿主 I/O 授权、pause 与 GC 不在此断言。
  (get (language-capabilities) :remote-restart)
  ;; => false
  (get (get (language-capabilities) :engines) :js)
  ;; => true（cli/app 面）或 false（纯 core 嵌入）",
};

/// Install the query service bindings into the root environment.
/// Additive only: existing registrations and signatures are untouched.
pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "describe-symbol".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("describe-symbol", describe_symbol_fn)
                .with_metadata(&DESCRIBE_SYMBOL_META),
        )),
    );
    env.set_fn(
        "help".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("help", help_fn).with_metadata(&HELP_META),
        )),
    );
    env.set_fn(
        "doc".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("doc", doc_fn).with_metadata(&DOC_META),
        )),
    );
    env.set_fn(
        "apropos".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("apropos", apropos_fn).with_metadata(&APROPOS_META),
        )),
    );
    env.set_fn(
        "module-exports".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("module-exports", module_exports_fn).with_metadata(&MODULE_EXPORTS_META),
        )),
    );
    env.set_fn(
        "language-capabilities".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("language-capabilities", language_capabilities_fn)
                .with_metadata(&LANGUAGE_CAPABILITIES_META),
        )),
    );
}

# B0 表面全景审计（0.4 战役 T1 前置）

日期：2026-11-11。方法：0.3 release 引擎 CLI 探针实跑（`/Volumes/Data/Projects/zio-03-wt/release-0.3/target/release/zio-cli`）+ worktree plan/0.4-campaign（基点 316a9d1）静态 grep。目的：在 B2/B3 动工前钉死现状表面事实、修订 ADR-044 数字与判别规则、产出迁移清单。探针脚本 /tmp/lisp2-probe*.zio、/tmp/b0-probe*.zio（临时）。

## 一、事实清单

**F1 单命名空间三面实证。** AST 面：`eval.rs` 符号求值仅 `env.get(s)` → 限定名回退 → wasm 符号回退，无函数槽；头位分派 `eval_list`：`is_special_form_name`（37 名）→ 头位**按值求值** → `Value::Macro` 检查 → 调用。编译面：`compiler.zio` zc 头位走 `interpreter/env :lookup` 同一 env 链。VM 面：ADR-039 槽缓存沿 env path generation 钉住。三面全部单命名空间，与探针 1（`(let [f 42] (f 1))` 报 not a function）一致。

**F2 `fn` 今天已接受四种参数形态（探针 p1~p5 全过）。** 向量单 arity `(fn [x y] …)`、**列表单 arity `(fn (x y) …)`**、向量多子句 `(fn ([x] …) ([x y] …))`（L1）、**列表多子句 `(fn ((x) x) ((x y) (+ x y)))`**。判别规则已在 `compiler.zio zc-multi-clause?`：params 槽为列表且首元素为顺序集合 → 多子句；首元素为符号 → 单 arity。**这把 defun 双形态的判别问题降为「沿用 fn 既有规则」，零新逻辑。**

**F3 `#'` = quote 糖，编译面产生常量化符号。** 探针对照：`#'f` 打印 `f`（即 `(quote f)`）；`(map #'f [1 2 3])` 报 not a function: f（quote 把符号 f 本身作为常量传给 map）；`(map f [1 2 3])` 成功（裸符号经槽解析为函数值）。即：编译面裸符号=值解析，quote=字面符号，`#'` 作为函数引用**无效**。全仓 `#'` 实际消费：`apps/site/content/syntax.org` 1 处示例（`#'map`）+ book/plan 提及，迁移成本≈0（且 `#'map` 翻转后仍工作——map 进函数槽）。

**F4 def 家族注册清单。** 特殊形式 37 名（`special/mod.rs`）。定义类：`def`、`defn`、`defmacro`、`defclass`、`defgeneric`、`defmethod`、`defpackage`。**核心无** defun/defvar/defparameter/defconstant/flet/labels——由 `libs/std/cl.zio` 宏提供；**cl.zio 现役 `defun` 宏类型化拒绝 CL 括号参数**（「parameters must be a zio vector」），与 B3 的核心 defun 直接冲突。`query.rs`/`query_metadata.rs` 的 def* 字符串是 apropos 元数据非新表单。

**F5 宏 = env 值绑定（Value::Macro），编译面宏优先于用户 defn。** 探针 p6：`(do (defn when [x] 999) (when 1))` → nil——core.zio 的 `when` 宏（编译器 env 可见）展开为 nil，defn 的函数被无视（WP-02 双 env 隔离的既有效应，book §3.1 已文档化同名遮蔽规则）。**B2 设计注记：Lisp-2 后 defmacro 应写函数槽（宏=函数槽条目带 macro 标记，CL 同型），头位解析=函数槽查找→macro 标记→展开；defn 写值槽，与宏名共存不冲突。**

**F6 缺口确认。** 无 `funcall`、无 `var`、无 `function` 特殊形式；谓词仅 `fn?`（无 `function?`）。B2/B3 需补：`(function x)`、`funcall`、`function?`（或 fn? 扩展语义，B3 定）。

**F7 ADR-039 槽缓存适配点。** `SlotTarget` 三态（Cached path+generation / Uncached(value) for 限定名 / 未解析）；缓存假设「一个 env 链一个解析结果」。Lisp-2 适配：函数槽解析序（词法函数绑定→全局函数槽→值回退）每级各有 generation，缓存 key 需含解析级别；`vm/engine.rs` resolve_slot_target 单点改造，AC-039 合同回归兜底。

**F8 HOF 值消费者清单。** native：`apply`/`filter`/`map`/`reduce`（collections.rs）+ `future-call`/`chan` 回调面（concurrency.rs）；stdlib defn 系：`partial` 等（core.zio）。defun 名传 HOF 需 `#'`/`function`——迁移指南必备节。

**F9 面积（worktree 316a9d1 实测，取代 ADR-044 草案的 ≈267）。** bootstrap 资产 **313** 处 `(defn `：evaluator.zio 100、compiler.zio 82、core.zio 65、reader.zio 28、expand.zio 23、analyze.zio 14、assets/tests/macros.zio 1。libs **94**：tensor 29、vector 14、numeric 12、datalog 11、cli 10、interop/js 8、persistent 6、entity 4。langs/core/tests：23 文件 175 处。语料（book/blog/site/examples）**19 文件**：book/language-reference.md、book/sicp-guide.md、book/syntax-reference.md、blog/01-hello-eval.md、blog/05-compiler-vm-gc.md、blog/language-philosophy.md、blog/06-restarts-help-harness-mcp.md、site 的 cl-compat/syntax/contribute/intro/sicp-guide/tutorial.org、examples/macros.zio、examples/basics.zio、examples/scripting.zio、examples/toolchain/{app,semantics,query}.zio。

**F10 ZOS 已是括号参数。** `zos_forms.rs` defgeneric/defmethod 括号 lambda-list + 注册表分派，call-next-method 在列。defun 主面落地后 ZOS 与 defun 括号形态表面一致，仅语义不同（arity 糖 vs 类型分派）。

## 二、表面对照表（今天 → ADR-044 目标）

| 表单/机制 | 今天归属 | ADR-044 目标 | 迁移动作 |
| --- | --- | --- | --- |
| `defn`/`fn` | 值槽（单命名空间） | 值槽，**永久别名**，行为零变化 | 无（文档声明） |
| `def` | 值槽 | 值槽 | 无 |
| `defun` | cl.zio 宏（拒括号，要求向量） | **核心特殊形式**，写函数槽 | B3 新建 + **cl.zio 宏退役**（否则编译面遮蔽核心表单，F4/F5） |
| `defmacro` | env 值绑定（Value::Macro） | 函数槽条目（macro 标记） | B2 语义微调，展开机制不变 |
| `defgeneric`/`defmethod` | ZOS 注册表 | 不变（严格括号，类型分派） | 无 |
| `#'x` | `(quote x)` 糖（无效引用） | `(function x)`，函数槽解析 | B2 翻转 + syntax.org 示例更新 |
| 头位解析 | 词法值→全局值 | 词法函数→全局函数槽→值回退 | B2 核心 |
| `(let [f 42] (f 1))` | 报错（值遮蔽头位） | defun 名→调用函数；defn 名→照旧报错 | 合同双面钉板 |
| `let`/`let*`/`loop`/`when-let`/`if-let` | 值绑定 | 不变（值槽） | 无 |
| `labels`/`flet` | cl.zio→letfn 别名（顺序绑定、无自递归） | 函数槽词法绑定，labels 自递归修复 | B3 |
| HOF 传 defun 名 | 不适用 | 需 `#'`，报错消息附提示 | B2 错误分型 |
| 多 arity | defn 向量子句（L1） | defun 向量子句同机 + 列表子句（F2 判别）+ 括号单 lambda-list（&optional/&rest/&key） | B3 |

## 三、对 ADR-044 的修订（已随本审计落 adrs.md）

1. **判别规则细化（决定 4）**：defun 名后首元素为**向量** → case-lambda 向量子句；为**列表且首元素为顺序集合** → case-lambda 列表子句（F2 先例，复用 L1 解糖）；为**列表且首元素为符号** → 单一 CL lambda-list（&optional/&rest/&key）。三态判别沿用 `zc-multi-clause?` 既有逻辑，仍是「语法不相交、零歧义」。
2. **面积数字更新（背景）**：≈267 → 313（bootstrap）+ 94（libs）+ 175（tests）；语料 19 文件（F9 清单）。
3. **cl.zio defun 宏退役（决定 7 补注）**：B3 核心表单落地同片删除 cl.zio defun 宏——编译面同名宏会遮蔽核心特殊形式（F5 机制），不删则 defun 主面失效。
4. **defmacro 归属（决定 1 补注）**：defmacro 写函数槽（macro 标记），头位函数槽命中即展开；p6 实证的「用户 defn 不遮蔽编译器宏」行为在值槽/函数槽分域下自然成立。

## 四、迁移清单（B5/B6 执行底稿）

- **自举重写（B5）**：evaluator.zio（100）、compiler.zio（82）、core.zio（65）、reader.zio（28）、expand.zio（23）、analyze.zio（14）——defn→defun（向量形态直译，行为等价由 self-build 字节相等裁决）；core.zio 的 defmacro 系不动（B2 后宏语义不变）。
- **libs（可选，别名兜底）**：94 处；建议仅 tensor/numeric/vector/datalog 风格迁移或整体保留 defn，B5 后按锚点影响决定。
- **语料（B6 机械迁移）**：F9 的 19 文件 + tests 23 文件（合同自愈，无需手改，跑绿即证）。
- **`#'` 清单**：syntax.org:65（描述句改写）+ syntax.org:68（`#'map` 示例——翻转后仍有效，可保留并加注）；book/syntax-reference.md 的 dispatch 描述同步。
- **cl.zio**：defun 宏退役；defvar/defparameter/defconstant/labels/flet 的 B4 吸收按台账执行；cl_compat 合同 25 项翻转。

## 五、B2/B3 合同矩阵输入（lisp2_contract 起草清单）

阴影双面（defun 名 let 遮蔽不生效 × defn 名生效，AST/编译/VM 三面）；`#'` 双向（函数槽命中/值槽 miss 报错消息含 `#'f` 提示）；头位解析序全分支（词法函数→全局函数槽→值回退→undefined function）；`unbound variable` vs `undefined function` 分型；funcall/apply×函数对象；fn 四形态回归钉板（F2）；defun×call-cc（实参位/initializer 位/嵌套，P1 盲区教训）；defun×dynamic-wind；defun×let 混合阴影；&optional initform 求值时机×let 交互；&key 未声明键分型；labels 自递归。

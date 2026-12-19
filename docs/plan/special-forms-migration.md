# 特殊形式收敛迁移清单（TASK-8）

> 日期：2026-12-15。状态：**计划**（本文件不改实现、不改既有合同）。当前注册表仍为
> 62 个 `special_form_handler` 臂；18 个核心特殊形式的收敛**尚未开始**。本文把
> 「63 → 18」的口径按当前树对账，给出逐臂分类、分步迁移清单、每步前置等价合同与
> 删除条件，并记录剩余间接 `perform` 面的测试与已知限制。
>
> 相关裁决：ADR-087 D7（18 核心、迁移非新增）、ADR-088 D1／§5.1（`handler` 换
> `handle`、`handle` 保留为等义内联语法、退出钩子同帧）、ADR-096／097／098（语法
> 切换、模块头唯一形态）、ADR-093（18 名单不变）、R-EVAL-16。参见
> [`syntax-audit.md`](syntax-audit.md)。

## 0. 计数与来源对账

事实来源（2026-12-15 核对当前工作树）：

| 来源 | 数字 | 说明 |
|---|---|---|
| `special/mod.rs::special_form_handler` | **62** | 当前唯一分发源的注册臂数 |
| `core_special_forms_contract.rs::DISPATCH_ARMS` | **62** | 与注册表同集（S0 已补 `reexport`，并由反向一致性测试钉住） |
| `builtins/query.rs::SPECIAL_FORMS`（帮助表） | **62** | 与注册表同集（S0 已补 `reexport` 行；`(help 'reexport)` 可达） |
| `docs/plan/status.md` | **62** | 生成器 `tools/zio/project-status.zio::count-special-forms` 只数分发表，结果与注册表一致 |
| `docs/book/syntax-reference.org` | **62** | 已同步：62 名清单补入 `reexport`，并注明其为仅限模块头、体调用按 `invalid-form` 拒绝的子句 |
| `docs/book/07-vm-artifacts-roadmap.org` | **62 → 18** | 已同步：「61/43」改为「62/44」，并注明 `reexport` 已补入 |
| `docs/plan/syntax-audit.md`（2026-12-08 快照） | 63 | 写于 ADR-096／097／098 切换前，仍列 `defn`／`lambda` |
| ADR-087 原文 | 59 | 采纳时的历史基数，保留为历史引文 |

口径变化链：63（审计快照，含 `defn`／`lambda`）→ ADR-096 切换去掉 `defn`／`lambda`
（−2）并加入 `reexport`（+1）→ **62**。因此当前差额是 **62 → 18（或 18 + `handle`
内联等价 = 19 个保留头）**，不再沿用 63／45 的旧算法。

## 1. 目标 18 与「保留头」

ADR-087 D7 的 18 个核心特殊形式（ADR-088 D1 把 `handle` 换成 `handler`）：

`quote`、`if`、`do`、`let`、`fn`、`def`、`set!`、`function`、`flet`、`labels`、
`loop`、`recur`、`defmacro`、`defsyntax`、`module`、`require`、`export`、`handler`

`handle` 按 ADR-088 §1 保留为 `(with-handler (handler clause...) (fn () body))` 的
等义内联语法并在 `ADOPTED_RESERVED`（19 个保留头）中钉住。`handle` 未来是保留
内联语法臂还是由展开层改写到 `handler` 尚未裁决（见 §6 开放项 O2）。

## 2. 当前 62 臂分类清单

分类词：**canonical**（18 核心）、**inline-alias**（等义内联）、
**macro-candidate**（宏等价候选）、**ordinary-candidate**（普通函数候选）、
**legacy/duplicate**（退役／占位／重复）、**open**（方向未定）。
`面` 列：`AST+VM` = Stage-0 AST 面与指令 VM 均实现；`VM-only` = AST 面按
ADR-021／ADR-043／ADR-088／ADR-089 类型化拒绝，仅指令 VM。

**VM-only 机制面（AST 面类型化拒绝）**：当前共 8 个臂在 Stage-0 AST 面拒绝、
仅在指令 VM 可用：`handler`（canonical）、`handle`（inline-alias）、
`perform`／`call-cc`／`dynamic-wind`／`%with-extent`（ordinary-candidate）、
`defassembly`／`zio--assembly-frame`（open）。这些臂按下表主分类归组；
「AST 面拒绝」是它们的当前面约束，不是目标分类本身（`perform` 等按
ADR-087 D7 最终降为普通内置函数时，AST 面的拒绝合同须在 S7 显式保留或改写）。

### 2.1 canonical（18）

| 形式 | 面 | 实现锚点 | 消费者与风险 |
|---|---|---|---|
| `quote` | AST+VM | `special/data.rs::do_quote` | 全部代码；与 reader `'` 绑定，不可动 |
| `if` | AST+VM | `special/control.rs::do_if` | 全部代码；短路语义 R-EVAL-02 |
| `do` | AST+VM | `special/control.rs::do_do` | 全部代码；唯一序列形式 R-EVAL-03 |
| `let` | AST+VM | `special/letloop.rs::do_let`、`patterns.rs` | 全部代码；成对绑定 + 解构解糖 |
| `fn` | AST+VM | `special/bindings.rs::do_fn`、`patterns.rs::expand_fn_params` | 全部代码；多分支／惰性 initform |
| `def` | AST+VM | `special/bindings.rs::do_def` | 全部代码；值槽定义 |
| `set!` | AST+VM | `special/data.rs::do_set` | 全部代码；拒绝函数槽名 |
| `function` | AST+VM | `special/bindings.rs::do_function` | 全部代码；`#'` 读法、函数槽 |
| `flet` | AST+VM | `special/bindings.rs::do_flet`、`do_flet_labels` | 库与测试；捕获外层 |
| `labels` | AST+VM | `special/bindings.rs::do_labels`、`do_flet_labels` | `letfn` 宏展开目标；自/互递归 |
| `loop` | AST+VM | `special/letloop.rs::do_loop` | 全部代码；并行入口 |
| `recur` | AST+VM | `special/letloop.rs::do_recur` | 尾位约束 R-EVAL-09 |
| `defmacro` | AST+VM | `special/bindings.rs::do_defmacro`、`macros.rs` | `core.zio` 宏；L0 非卫生 |
| `defsyntax` | AST+VM | `special/bindings.rs::do_defsyntax`、`hygiene.rs` | `core.zio` 卫生宏；定义处卫生 |
| `module` | AST+VM | `special/module_forms.rs::do_module`、`module.rs` | 唯一文件头（ADR-098） |
| `require` | AST+VM | `special/module_forms.rs::do_require` | 文件头与脚本顶层 |
| `export` | AST+VM | `special/module_forms.rs::do_export` | 文件头与体拒收 |
| `handler` | VM-only | `special/mod.rs`（AST 拒绝）；`vm/convert.rs::Instruction::Handler` | ADR-088 一等处理器；`handle`／`with-handler` 共用 |

### 2.2 inline-alias（1）

| 形式 | 面 | 实现锚点 | 消费者与风险 |
|---|---|---|---|
| `handle` | VM-only | `special/mod.rs`（AST 拒绝）；`vm/convert.rs`／`vm/engine.rs` | ADR-088 §1 等义内联语法；与 `handler` 同语义，保留为 19 个保留头之一 |

### 2.3 macro-candidate（21）

| 形式 | 面 | 实现锚点 | ADR-087 D7 去向 | 消费者与风险 |
|---|---|---|---|---|
| `quasiquote` | AST+VM | `special/data.rs::do_quasiquote` | 宏 | `core.zio` 宏与库；reader 反引号；嵌套深度/拼接错误 |
| `unquote` | AST+VM | `special/mod.rs::unquote_outside_quasiquote`（仅拒绝） | 模板内部记号 | 模板外占位臂；随 `quasiquote` 迁移，需保留模板外类型化拒绝 |
| `unquote-splicing` | AST+VM | `special/mod.rs::unquote_splicing_outside`（仅拒绝） | 同上 | 同上；非序列拼接错误 |
| `and` | AST+VM | `special/control.rs::do_and` | 宏 | bootstrap 编译器大量使用；短路、`(and)`=true；同名库函数 `#'and` 需保留 |
| `or` | AST+VM | `special/control.rs::do_or` | 宏 | 同上；`(or)`=nil |
| `cond` | AST+VM | `special/control.rs::do_cond` | 宏 | 同上；`else`／无命中 nil |
| `let*` | AST+VM | `special/letloop.rs::do_let_star` | 宏 | `libs/numa`、`libs/rill`、`libs/std`、`assets/compiler/*`、`core.zio`；顺序绑定+解构 |
| `defvar` | AST+VM | `special/bindings.rs::do_defvar` | 宏 | 测试面；已绑定不重求值；ADR-088 Fluid 语义未落地 |
| `defparameter` | AST+VM | `special/bindings.rs::do_defparameter` | 宏 | 测试面；每次重置 |
| `defconstant` | AST+VM | `special/bindings.rs::do_defconstant` | 宏 | 测试面；异值拒绝 |
| `defun` | AST+VM | `special/bindings.rs::do_defun` | 宏（D7 明列） | **与 ADR-096 S1 主面冲突**：全部脚本/库；函数槽写入、多分支、惰性 initform；见开放项 O1 |
| `multiple-value-bind` | AST+VM | `special/mvalues.rs::do_multiple_value_bind` | 宏 | 多值测试；缺值补 nil、多余丢弃 |
| `multiple-value-call` | AST+VM | `special/mvalues.rs::do_multiple_value_call` | 宏（审计目标；D7 未逐字点名） | 多值测试；实参数动态拼接 |
| `defclass` | AST+VM | `special/zos_forms.rs::do_defclass` | 宏 | `libs/zio/{io,proc,http}.zio`、`libs/std`、apps；构造期求值顺序与事务 |
| `defgeneric` | AST+VM | `special/zos_forms.rs::do_defgeneric` | 宏 | `libs/zio/io.zio` 等；泛型对象身份与分派缓存 |
| `defmethod` | AST+VM | `special/zos_forms.rs::do_defmethod` | 宏 | 同上；`:around`/`:before`/`:after`、`:in` 层、特化器 |
| `call-next-method` | AST+VM | `special/zos_forms.rs::do_call_next_method` | 宏（审计目标） | 方法组合；读 `*next-method*` 绑定 |
| `try` | AST+VM | `special/zos_forms.rs::do_try`、`parse_catch_clause` | 宏 | `libs/rill/cli.zio`、测试；类选择器预解析、正序匹配、`finally` |
| `with-handlers` | AST+VM | `special/condition.rs::do_with_handlers` | 宏 | 条件测试；旧同步面，ADR-088 目标 `handler` |
| `restart-case` | AST+VM | `special/condition.rs::do_restart_case` | 宏 | 重启测试；`RestartRequested` 不被 `catch` 拦截 |
| `unwind-protect` | AST+VM | `special/condition.rs::do_unwind_protect` | 宏 | 测试；全路径清理、原错误优先 |

### 2.4 ordinary-candidate（12）

| 形式 | 面 | 实现锚点 | ADR-087 D7 去向 | 消费者与风险 |
|---|---|---|---|---|
| `documentation` | AST+VM | `special/doc_forms.rs::do_documentation` | 普通内置函数 | 帮助/文档测试；只读查询 |
| `set-documentation` | AST+VM | `special/doc_forms.rs::do_set_documentation` | 普通内置函数（D7 仅点名 `documentation`；同族） | 文档测试 |
| `values` | AST+VM | `special/mvalues.rs::do_values` | 普通内置函数 | 全部多值路径；写多值寄存器（ADR-050）；非一等函数值 |
| `multiple-value-list` | AST+VM | `special/mvalues.rs::do_multiple_value_list` | 普通内置函数（审计目标） | 多值测试 |
| `nth-value` | AST+VM | `special/mvalues.rs::do_nth_value` | 普通内置函数（审计目标） | 多值测试 |
| `condition?` | AST+VM | `special/condition.rs::do_condition_q` | 普通内置函数（审计目标） | 条件测试 |
| `invoke-restart` | AST+VM | `special/condition.rs::do_invoke_restart` | 普通内置函数 | 重启测试；非局部转移 |
| `find-restart` | AST+VM | `special/condition.rs::do_find_restart` | 普通内置函数 | 重启测试；查找动态链 |
| `perform` | VM-only（另注册普通函数） | `special/mod.rs`（AST 拒绝）；`vm/engine.rs`（`Instruction::Perform`）；`builtins/collections.rs::perform_fn` | 普通内置函数 | 双入口（特殊臂 + 普通函数）；效应全合同；见 §5 |
| `call-cc` | VM-only | `special/mod.rs`（AST 拒绝）；`vm/engine.rs`（CallCC） | 普通内置函数 | 续体测试；AST 面须保留类型化拒绝 |
| `dynamic-wind` | VM-only | `special/mod.rs`（AST 拒绝）；`vm/engine.rs`（DynamicWind/End） | 普通内置函数 | `dynamic_wind_contract`、`extent_contract`；钩子与 Extent 配对 |
| `%with-extent` | VM-only | `special/mod.rs`（AST 拒绝）；`vm/engine.rs`（WithExtent） | 内部原语（`%` 前缀） | `libs/zio/io.zio`、`extent_contract`；`:once`/`:each-exit`/`:reenter` 策略 |

### 2.5 legacy/duplicate（4）

| 形式 | 面 | 实现锚点 | 现状与风险 |
|---|---|---|---|
| `error!` | AST+VM | `special/condition.rs::do_error_bang` | R-ERR-08 目标退役（改用 `error`）；`libs/zio/{http,io,proc}.zio` 仍大量使用 |
| `signal-condition!` | AST+VM | `special/condition.rs::do_signal_condition` | R-ERR-08 目标退役（改用 `signal`，已注册内置函数） |
| `defpackage` | AST+VM | `special/zos_forms.rs::do_defpackage` | ADR-087 D4／R-MOD-13 移出核心；`package-*` 内建并存 |
| `reexport` | AST+VM（仅拒收） | `special/module_forms.rs::do_reexport` | ADR-098 头子句；体臂只报 `invalid-form`；不在 18；已有帮助行并在 `DISPATCH_ARMS`（S0） |

### 2.6 open（6）

| 形式 | 面 | 实现锚点 | 未决点 |
|---|---|---|---|
| `deflayer` | AST+VM | `special/layer_forms.rs::do_deflayer` | ADR-089 轨道 B；不在 18，去向（保留特殊形式／宏／Shape）未裁决 |
| `with-layers` | AST+VM | `special/layer_forms.rs::do_with_layers` | 同上；动态 Extent 与续体切片规则 |
| `without-layers` | AST+VM | `special/layer_forms.rs::do_without_layers` | 同上 |
| `update-class` | AST+VM | `special/zos_forms.rs::do_update_class` | ADR-068 事务化重定义；D7 未点名；迁宏或保特殊形式未定 |
| `defassembly` | VM-only | `special/mod.rs`（AST 拒绝）；`vm/assembly.rs` | ADR-089 §2.3 编译面机制；不在 18，归属未定 |
| `zio--assembly-frame` | VM-only | `special/mod.rs`（AST 拒绝）；`assets/std/core.zio` `with-assembly` 展开 | 内部帧头，不供直接书写；同上 |

## 3. 分步迁移清单（62 → 18）

每一步的前置条件是**先补等价合同**：同一组源程序在旧特殊形式与替代实现（宏展开
或普通函数）上，AST（Stage-0）／VM（编译面）／meta（元求值器）可见结果相同：

- **绑定**：引入／遮蔽／捕获的变量与函数槽身份一致；宏展开不捕获调用点名字
  （`defsyntax` 卫生），参数解构与惰性 initform 的绑定时机一致；不改变 Lisp-2
  头位解析。
- **求值顺序**：实参与子式左到右各求值一次；短路／惰性／initform 时机一致；
  遇到错误时已发生的副作用集合一致。
- **错误**：错误类别（`invalid-form`／`type-error`／`condition` 类别名）与
  可观察文本、span（R-ERR-02 归调用点）一致；原错误优先／清理折叠规则一致。
- **控制转移**：尾位保持（`recur`、TCO）、`perform`／`resume` 穿透、定界续体
  捕获与恢复、`Extent` 配对、`call/cc` 与重启转移、多值交付一致。
- **源等价**：表面书写不变（迁移是「旧形式 → 宏／函数」，不是新语法）；
  `macroexpand` 结果稳定；`#'name`／`call`／`apply`／头位与模块导入导出行为
  一致；`must`：对照测试与既有三面合同（`contracts`、conformance、Org 语料）
  全部保持绿。

删除条件统一要求：①新增的等价合同（含双实现对照）通过三面；②三处扫描表同步
更新——`special/mod.rs` 臂、`builtins/query.rs::SPECIAL_FORMS`、
`assets/compiler/compiler.zio::zc-special-ops` 与元求值器 `zi-e-special`；
③`core_special_forms_contract.rs::DISPATCH_ARMS` 与帮助表同步；④仓库内消费者
（`langs/core/assets/**`、`libs/**`、`apps/**`、`examples/**`、测试）已迁移；
⑤帮助表行迁到宏／内置函数的文档面。

### S0 基线与镜像校准（**已完成**，2026-12-15）

- 形式：`reexport`（以及 `DISPATCH_ARMS`／帮助表缺口）。
- 动作（已实做）：保留 `reexport` 体臂作为 ADR-098 的拒收占位；在
  `builtins/query.rs::SPECIAL_FORMS` 补 `reexport` 帮助行；在
  `core_special_forms_contract.rs::DISPATCH_ARMS` 补 `reexport`；新增
  `registry_dispatch_arms_match_mirror_and_help_table`，从
  `special/mod.rs::special_form_handler` 解析注册臂名并与 `DISPATCH_ARMS`、
  `SPECIAL_FORMS` 做集合相等＋无重复断言（注册表↔镜像↔帮助表三方一致）。
  同步修正 `syntax-audit.md` 事实。
- 删除条件（已满足）：镜像与帮助表均 62 行且与注册表逐名相等；反向一致性测试
  在注册表增删臂而镜像／帮助表未同步时失败。
- 非目标：不触碰 18 核心名；不改变 `reexport` 合法用法；`reexport` 体臂是否在
  后续收敛中删除仍属 S8 的未决项（见 O3）。

### S1 文档查询函数化：`documentation`、`set-documentation`

- 等价合同：参数求值一次左到右；错误类别（非法目标／未知名字）；查询不求值目标；
  文档修改的可见性与 `help` / `describe` 输出一致；`#'documentation`、`call`、
  `apply` 可用；模块导出与导入双槽保真；AST／VM／meta 三面一致。
- 删除条件：普通内置函数在函数槽注册，头位调用与 `#'` 同义；两臂与
  `zc-special-ops` 条目删除；文档测试全绿。
- 非目标：不放宽／改变 docstring 提取（ADR-080）或帮助格式。

### S2 多值族：`values`、`multiple-value-list`、`nth-value` 函数化；`multiple-value-bind`、`multiple-value-call` 宏化

- 等价合同：零值／单值／多值交付（ADR-050）；普通单值上下文取主值；`values`
  不是一等函数值而 `multiple-value-list`／`nth-value` 是；非顺序实参求值次数；
  宏展开的绑定卫生与缺值补 nil／多余丢弃；错误（非法绑定列表、非序列拼接）；
  控制转移：`perform` 恢复、`resume` 多值、`&result` 多值、尾位保持一致。
- 删除条件：`mvalues` 合同与 `multiple_values_contract` 全绿；`values` 三面同一
  实现；`zc-special-ops` 与 meta 表移除这五项；宏在 `core.zio` 定义并经三面加载。
- 非目标：不改多值寄存器／交付协议；不新增多值形式。

### S3 条件与重启族：`try`、`with-handlers`、`restart-case`、`unwind-protect` 宏化；`condition?`、`invoke-restart`、`find-restart` 函数化；随后退役 `error!`、`signal-condition!`

- 等价合同：类选择器在建保护体前预解析（R-ERR-09）；`catch` 正序匹配与类别表；
  `RestartRequested` 不被 `catch` 拦截；`unwind-protect` 全路径清理与原错误优先、
  ADR-064 双报折叠；重启转移（`invoke-restart` 非局部转移、`find-restart`
  返回可调用值）；条件实例身份（`eq?` 同一实例）；error/signal 的 mode 差异
  （resumable vs abortive，`&result` 跳过规则）；源等价与 span。
- 删除条件：R-ERR-08 目标完成；`error!`／`signal-condition!` 的仓库内消费者
  （`libs/zio/{http,io,proc}.zio` 等）先改为 `error`／`signal`，再删臂；三面合同
  与 `condition_delivery_contract`／`condition_restart_contract` 全绿；宏定义
  不依赖被删特殊形式。
- 非目标：不引入新条件分类学（OPEN-ERR-A 仍未裁决）；不把 `error!` 与 `error`
  的差异静默合并到旧表面。

### S4 派生控制宏：`and`、`or`、`cond`、`let*`、`quasiquote`（及 `unquote`／`unquote-splicing` 占位臂）

- 等价合同：短路与子式求值一次；`(and)`=true、`(or)`=nil、`cond` 无命中 nil、
  `else` 无条件；`let*` 顺序绑定、成对绑定与解构的 init 顺序、遮蔽与惰性
  initform；`quasiquote` 嵌套深度、列表／向量拼接、映射 unquote、模板外
  `unquote` 与非序列拼接的类型化拒绝；错误 span；控制转移（`recur` 与尾位、
  `perform`／`resume` 穿透）；同名库函数 `#'and`／`#'or` 与函数槽不受影响；
  宏卫生与 `macroexpand` 稳定性；bootstrap 源（`assets/compiler/**`、
  `assets/std/**`）在 Stage-0 自举链上仍可编译。
- 删除条件：宏在 `core.zio` 实现并经三面加载；`let*`／`and`／`or`／`cond`／
  `quasiquote` 臂、`zc-special-ops` 与 meta 表条目删除；`unquote` 占位臂随
  模板宏迁移并保留同等错误；`lisp2_*`、`stdlib_*`、`control_*`、三面合同与
  Org 语料全绿。
- 非目标：不新增 `begin`／`progn`；不改变 `and`／`or` 同名函数的行为；不引入
  局部宏 `macrolet`（ADR-087 开放项）。

### S5 绑定声明宏：`defvar`、`defparameter`、`defconstant`、`defun`

- 等价合同：`defvar` 已绑定不重求值、返回当前值；`defparameter` 每次重置；
  `defconstant` 异值类型化拒绝；与 pending／未初始化绑定（ADR-062）交互；
  `defun` 写函数槽、参数表两形态（单表＋多分支）、惰性 initform、`&rest`／`&key`、
  参数解构、`#'name`／`function` 读取、模块导出；AST／VM／meta 三面一致与
  span。`defun` 宏化方案必须先定 O1（宏展开目标不能引入新语义）。
- 删除条件：宏与现有行为逐项对照通过（`multi_arity_contract`、`lambda_list_*`、
  `uninitialized_binding_contract`、`lisp2_pure_contract`）；`zc-special-ops` 与
  meta 表同步；`defvar` 与 ADR-088 Fluid 的最终形态一致后删除臂。
- 非目标：不引入未采纳的 `binding` Fluid 形式；不改函数槽解析顺序。

### S6 ZOS 对象族：`defclass`、`defgeneric`、`defmethod`、`call-next-method`

- 等价合同：类名／父类／槽／选项的求值时机与顺序；事务化定义／提交失败回滚；
  C3 线性化与类修订钉住（ADR-068）；方法组合顺序（`:around` → `:before` →
  主链 → `:after`）及 `call-next-method` 链绑定（含多次调用／挂起）；`:in`
  动态层分派（ADR-089）；错误（无适用方法、无主方法、不兼容重定义、无迁移函数）；
  控制转移（方法体 `perform`／挂起／恢复）；源等价（宏展开可见面与对象身份）。
- 删除条件：宏实现（`core.zio`）与 `zos_contract`、`amop_contract`、
  `update_class_contract`、`layer_contract`、`toolchain_contract` 全绿；
  `update-class` 归属先裁决（O4）；臂与 `zc-special-ops` 同步删除。
- 非目标：不扩展 AMOP；不改泛型分派缓存失效合同；`deflayer` 三臂随 O4 另定。

### S7 VM 机制降普通函数：`perform`、`call-cc`、`dynamic-wind`、`%with-extent`

- 等价合同：四入口一致（直接语法、`#'name`、`call`、`apply`）以及经编译 HOF、
  泛型方法、退出钩子的间接入口；操作与参数求值顺序（op 先、实参左到右各一次）；
  `invalid-effect-id`／`unhandled-effect` 错误；定界续体捕获／恢复与 handle
  exit 可达性；`Extent` 配对与清理时机（`:once`、`:each-exit`、`:reenter`）；
  `call-cc`／`dynamic-wind` 的 AST 面类型化拒绝（ADR-021 stage-0）保持；
  根 IO consult 与调度器 `ParkEffect` 路径不变；`%with-extent` 保持内部原名。
- 删除条件：普通函数承载所有入口且 VM 指令仍由编译器在源码形上生成／复用；
  AST 面仍在同一位置给出原有类型化拒绝（补专门合同）；`effect_contract`、
  `extent_contract`、`continuation_*`、`dynamic_wind_contract`、
  `control_transfer_contract`、`scheduler_contract`、`host_io_contract` 全绿；
  臂与 `zc-special-ops`／meta 表同步删除，帮助行迁到内置函数。
- 非目标：不改变 ADR-088 效应语义；不把 `handle`／`handler` 降级（它们留在
  核心）；不删除 `%with-extent` 的内部机制身份。

### S8 退役与未决面：`defpackage`、`deflayer`、`with-layers`、`without-layers`、`update-class`、`defassembly`、`zio--assembly-frame`（以及 S0 保留的 `reexport` 体臂去留）

- 等价合同：`defpackage` 与 `package-*` 的替代／退役合同先立；`deflayer` 三臂与
  `defassembly`／`zio--assembly-frame` 先补齐 ADR 裁决后再定合同；`update-class`
  先定宏化或保留。`reexport` 体臂删除时须保留 ADR-098 的同类错误。
- 删除条件：对应 ADR 裁决 + 三面合同 + 消费者迁移完成。
- 非目标：在裁决前不删除、不合并、不改写这些形式的语义。

## 4. 已完成 vs 计划

已完成（历史事实，非本轮新增）：

- ADR-096 切换：`defn`、`lambda`、`funcall`、`letfn` 已从核心表面退场；`defun`／
  `fn`／`call`／`get`／成对绑定为当前主面。
- ADR-088：`handler`、`&result`、`&shallow`、`&once`、`&state` 基本面和局部
  `resume` 已落地；`with-handler` 为普通函数；退出钩子同帧执行。
- `perform` 已同时注册为普通函数（`builtins/collections.rs::perform_fn`）；
  `with-handler`、`with-open` 等已是普通函数／库宏。
- S0（2026-12-15）：`reexport` 帮助行与 `DISPATCH_ARMS` 补齐，
  `core_special_forms_contract.rs` 新增注册表↔镜像↔帮助表反向一致性测试；
  帮助表原有 8 个机制面行（`documentation`、`set-documentation`、
  `update-class`、`deflayer`、`with-layers`、`without-layers`、`defassembly`、
  `zio--assembly-frame`）保持。
- S3 首个切片（2026-12-18，Cut 26）：`condition?` 由特殊形式收敛为普通内置谓词
  （`builtins/predicates.rs::is_condition`），同步移除 `special/mod.rs`、
  `builtins/query.rs::SPECIAL_FORMS`、`compiler.zio::zc-special-ops`、
  `evaluator.zio::zi-e-special` 与 `core_special_forms_contract.rs::DISPATCH_ARMS`
  条目（62 → 61），保留 `Instruction::ConditionQ` 线格式向后兼容，并补齐
  `condition_q_promoted_to_builtin_agrees_across_faces` 等价合同。

**进行中**：61 → 18（S1–S8 其余项）。数量本身不是
首版硬门（ADR-087 D7，current.md C2），但每一步迁移都必须先有等价合同，不得以
收敛为名引入新语义。

## 5. 剩余间接 `perform` 面

`perform` 除直接 `(perform op ...)` 语法外，还有以下间接入口。2026-12-15 核对：

已有合同覆盖（`langs/core/tests/`）：

- `call #'perform`／`apply #'perform` 及子句中止完成 handle：
  `effect_contract::perform_slot_routes_match_the_syntax_face_semantics`、
  `effect_contract::call_face_abortive_clause_completes_the_handle`、
  `effect_contract::call_face_multi_resume_clause_value_completes_the_handle`。
- 普通函数经直接／`#'`／`call`／`apply` 与回调：
  `effect_contract::perform_helper_supports_function_reference_apply_and_callback_routes`。
- 编译 HOF（`map`／`reduce`／`filter`）回调：
  `effect_contract::perform_inside_a_map_callback_traverses_the_outer_handle`、
  `effect_contract::perform_inside_reduce_and_map_walk_in_traversal_order`、
  `prelude_artifact::a_prelude_callback_performing_an_effect_traverses_the_vm_frame_chain`。
- 泛型方法体（直接／`call`／`apply`、挂起、外层 handler 恢复、组合次序）：
  `zos_contract::the_direct_the_indirect_and_the_applied_call_reach_the_same_method_body`、
  `zos_contract::an_outer_handler_can_resume_a_perform_raised_inside_a_generic_method`、
  `zos_contract::the_around_before_after_and_call_next_method_order_survives_the_perform`。
- `with-handler` thunk 与 `(with-handler h (fn () (perform …)))`：
  `effect_contract` 的 `with-handler` 用例、`core_special_forms_contract::with_handler_*`。
- `dynamic-wind` body 内 `perform`：
  `effect_contract::perform_inside_wind_body_resume_in_order`；
  `before` 钩子内 `perform` 的类型化 S1 边界：
  `effect_contract::perform_inside_a_wind_before_thunk_is_a_typed_boundary`。

本轮新增回归（此前无测试覆盖，证据见 `effect_contract.rs` 末尾）：

- 退出钩子（`dynamic-wind` `after` thunk）内 `perform` 被外层 handler 恢复，
  钩子剩余形式照常执行且体交付值保留，正常退出与错误展开两条路径：
  `effect_contract::perform_inside_a_wind_after_hook_resumes_and_keeps_the_body_delivery`。
- native Rust 回调面（`sort` 比较器）内 `perform` 命中 ADR-043 S1 类型化边界：
  `effect_contract::perform_inside_a_native_callback_face_is_the_typed_s1_boundary`。

已知限制（未改语义，记录在案）：

- **native 回调面**：Rust 原生高阶函数（`sort` 的显式比较器）、协议方法实现
  （`protocol-dispatch`）、类槽迁移函数（`update-class` migration）、
  `future-call` 的降级（无调度器）路径，其回调经 `eval::apply` 的嵌套调用面，
  无法到达外层 handle exit，`perform` 报类型化 S1 拒绝
  （`perform cannot reach its handle exit from a wind thunk or native callback
  (ADR-043 S1 boundary)`）。编译期 HOF（`map`／`reduce`／`filter`）已迁 Zio
  字节码（S6b）后不受此限。这是当前已记录的边界，`sort` 已由本轮测试钉住；
  其余三个面由 2026-12-15 CLI 探针确认同一错误（未各为它们加测试）。
- **退出钩子内 `decline`**：探针显示 `after` 钩子内的 `perform` 若命中不恢复的
  子句，子句值完成整个 `handle` 并跳过钩子余下形式（正常退出与错误展开均如此；
  错误展开时原错误被该结果替换）。`current.md` ADR-088 增补注写「decline … 仍在
  投递点以既有 S1 类型错误拒绝」；本轮探针在直接 `after` 钩子与钩子内的泛型
  方法体上观察到的是「子句值完成 handle、跳过钩子余下形式」。二者是否描述不同
  可达性路径需主代理核对（见 O6）；本轮未改实现、未加测试钉住。
- **`future-call` 跨 fiber**：调度器路径下 `future-call` thunk 运行在独立 fiber，
  创建方 fiber 的动态 handler 链不可见，thunk 内 `perform` 报
  `unhandled effect`；降级路径（无调度器）报上述 S1 边界。属 fiber 动态链隔离，
  非特殊形式问题。
- **`perform` 双入口**：`special/mod.rs` 的 VM-only 臂与
  `builtins/collections.rs::perform_fn` 普通函数并存；S7 迁移前两者语义须保持
  已有合同（`perform_slot_routes_match_the_syntax_face_semantics`）。

## 6. 需要 ADR／主代理裁决的开放项

> **2026-12-18 拍板更新（详见 [`v0.1-convergence-and-release.md`](v0.1-convergence-and-release.md)）**：
> - **O1 / O4（一步到位 61 → 19 + `deflayer` 裁决）**：`deflayer` / `with-layers` / `without-layers` 的**运行时机制**（`zos/layer.rs`、VM 动态帧槽、O(1) 分派缓存）留在 Layer 1 `zio-core`，**表面语法不进 18+1 核心特殊形式**，迁为 Prelude 宏 + 内部原语（`%define-layer`、`%with-layer-frame`）；`defassembly` / `zio--assembly-frame` 同理；`defun`（O1）以内部写槽原语支撑宏化。
> - **O5（退役批次）**：`error!` / `signal-condition!` / `defpackage` 作为 Batch 1A（Cut 29–30）优先清零退役。

- **O1 `defun` 的最终归类**：ADR-087 D7 明列 `defun`／`defn` 由宏实现；ADR-096
  S1 定 `defun` 为唯一具名函数主面。18 名单不含 `defun`。需要决定宏／展开目标
  （写函数槽的原语或保留特殊形式并修订 18 名单）。
- **O2 `handle` 保留形态**：ADR-088 D1 保留为等义内联语法，但未定是保留注册臂
  还是由展开层改写到 `handler`；`ADOPTED_RESERVED` 现钉 19 个头。
- **O3 `reexport` 体臂去留**：S0（2026-12-15）已选择保留体臂作为 ADR-098 的
  拒收占位，并补齐帮助行、`DISPATCH_ARMS` 与反向一致性断言。是否在 62 → 18
  收敛中删除该体臂（由编译器／头解析器保留同一拒收错误）仍待 S8 决定。
- **O4 Layer／Assembly／事务重定义归属**：`deflayer`、`with-layers`、
  `without-layers`（ADR-089 轨道 B）、`update-class`（ADR-068）、
  `defassembly`／`zio--assembly-frame`（ADR-089 §2.3）均不在 18，是否保留为
  特殊形式、迁宏或进入 Shape／装配层尚无条文。
- **O5 `error!`／`signal-condition!`／`defpackage` 退役版本**：R-ERR-08／
  R-MOD-13 只给方向；`libs/zio/{http,io,proc}.zio` 仍在用 `error!`，需先定
  迁移批次与 `package-*` 配套退役顺序。
- **O6 退出钩子内 `perform` 的 `decline` 语义**：探针观察（§5）与
  `current.md` ADR-088 增补注的 S1 拒绝表述不一致，需要裁决目标语义后再补
  合同与（若需要）实现修正。
- **O7 `call-next-method`／`multiple-value-call`／`set-documentation` 的归类**：
  审计目标为宏／函数，但本轮核对 ADR-087 D7 移出路径未逐字点名；按 D7
  「其余移出为普通内置函数或 `zio/core` 宏」可归入，但需在迁移该步前确认。
- **O8 `documentation`／`set-documentation` 与帮助表面**：迁为普通函数后，
  `(help 'documentation)` 等表面是否仍列在特殊形式帮助表，还是迁入内置函数
  文档面，需与 `SPECIAL_FORMS`／`describe` 合同一致后决定。

## 7. 明确非目标

- 不新增语言形式、不改变 18 名单、不追溯修改 ADR-087 D7 的历史基数 59。
- 不引入 Edition 变更或兼容分支；迁移保持同一表面。
- 不在迁移中顺手改变效应／续体／条件／ZOS 语义；未采纳项（Fluid `binding`、
  `with-lock`／`with-transaction`、`block`／`return-from`、`generator`／`yield`／
  `await`、错误分类学 OPEN-ERR-A、宏展开上限 R-MACR-05）不因迁移被引入。
- 不在本任务改生产代码或既有合同（仅新增了 §5 的两个间接 `perform` 回归）。


## 8. Phase 1（Cut 29–34）收官结算：61 → 19 锁定

截至 `feat/phase1-convergence`（Cut 29–34），`special_form_handler` 与 `SPECIAL_FORMS` 已全部收口并由 `core_special_forms_contract` 锁死在 **19 个保留头**（18 个 R-EVAL-16 核心特殊形式 + ADR-088 D1 `handle`）：

| 批次 | 计数变化 | 核心变更 |
| --- | :---: | --- |
| Cut 29 | 61 → 57 | 批量迁移 `libs/` 与 `assets/` 中全部 `error!`/`signal-condition!` 至 `error`/`signal` 并退役两臂；退役 `defpackage` 与 `reexport` 分发臂（保留体部 `reexport` 拒收）。 |
| Cut 30 | 57 → 37 | S1–S4 收敛：`documentation`/`set-documentation`/`values`/`invoke-restart`/`find-restart` 函数化；`and`/`or`/`cond`/`let*`/`quasiquote`/`unquote*`/`multiple-value-*`/`nth-value`/`try`/`with-handlers`/`restart-case`/`unwind-protect` 迁为 Prelude 宏 + `%` 内部原语；修复 `vm_condition_contract::unbalanced_dynamic_scopes_fail_without_leaking_into_the_next_run`。 |
| Cut 31 | 37 → 29 | S5–S6 收敛：`defun`/`defvar`/`defparameter`/`defconstant` 与 ZOS 对象族（`defclass`/`defgeneric`/`defmethod`/`call-next-method`）迁为 Prelude 宏 + `%` 内部原语，三面（AST/VM/Meta）保持文档字符串与槽文档完全等价。 |
| Cut 32 | 29 → 19 | S7–S8 收官：`perform`/`call-cc`/`dynamic-wind`/`%with-extent` 收归普通函数 + 编译器直降指令；`deflayer`/`with-layers`/`without-layers`/`update-class`/`defassembly`/`zio--assembly-frame` 迁为 Prelude 宏 + `%` 内部原语，`special_form_handler` 锁定 19 保留头。 |
| Cut 33 | 19（冻结） | `sort`（稳定归并排序 + `%default-lt`）与 `str-split`/`str-trim`/`str-replace` 迁至纯 Zio 字节码；新增 `sort` 比较器内 `perform`/`resume` 穿透合同，消除 `sort` 的 ADR-043 S1 边界。 |
| Cut 34 | 19（冻结） | `compiler.zio` 单值已知上下文省略冗余 `MvSeal` + 轻量常量折叠，精简 `dispatch.rs` 死分支；`builtins/json.rs` 收口为可选 `json` feature 宿主桥接胶水；完成双层发布级基准报告与契约冻结。 |

最终锁定的 19 个保留头：
`quote`, `if`, `do`, `let`, `fn`, `def`, `set!`, `function`, `flet`, `labels`, `loop`, `recur`, `defmacro`, `defsyntax`, `module`, `require`, `export`, `handler`, `handle`。

### 8.1 `%` 内部特殊原语清减（Cut 36: Batch A，25 → 19）

在 `special_form_handler` 锁定 19 头的基础上，开始收敛 `internal_primitive_handler` 中的 `%` 内部特殊原语：

- **Cut 36（Batch A，25 → 19）**：从 `internal_primitive_handler`、`compiler.zio` 与 `evaluator.zio` 移除 6 个低风险原语：
  - `%quasiquote` / `%unquote` / `%unquote-splicing`：迁入 `core.zio` 纯 Zio 宏展开器（`core--qq` 系列辅助函数），通过 `car`/`cdr` 递归对偶展开同步修复了 Cut 30 引入的点对尾部回归（`cl_pair_contract::quasiquote_keeps_the_tail_position`），并在 AST（`macros.rs::value_to_sexp_macro`）与 Meta（`expand.zio` + 私有 `zio--env :macro-arg-data`）两侧补齐 `defsyntax` → `defmacro` 的 `DsRef` 定义处卫生透传（保持公开 `value_to_sexp` / `syntax->data` 的 ADR-087 失真安全门禁不变）。
  - `%mv-list` / `%nth-value`：在 `core.zio` 宏中直接展开至 `%mv-call` + `(function list)` 与 `nth`（保留非负整数索引校验与求值顺序）。
  - `%call-next-method`：在 `core.zio` 宏中直接展开至 `(call *next-method* ...)`，保持 ZOS 直接分派快路径对 `*next-method*` 全局槽的检测语义不变。
  - 重建 `core.wire.json` / `core.zbw1.b64` / `hof.wire.json` / `hof.zbw1.b64` 资产。
- **Cut 38（Batch B/D 首批，19 → 17 + 文档补齐）**：
  - `%defparameter`：在 `core.zio` 直接展开至 `(def name init)`，在 `compiler.zio` 的 `def` 臂保留 `raw` 头为 `"defparameter"` 时的源码文档 span。
  - `%mv-bind`：在 `core.zio` 直接展开至 `(%mv-call (fn (&rest g) (let (...) ...)) val-form)`，完全复用 `%mv-call` 协议。
  - 补齐 `call-cc`、`dynamic-wind`、`%with-extent`、`%default-lt` 四个内置函数的 `NativeMetadata` 文档，`query_contract::every_root_native_and_special_form_is_documented` 恢复全绿。
  - 其余 17 个内部 `%` 原语中，5 个为动态帧/控制流核心（`%mv-call`、`%try`、`%with-handlers`、`%restart-case`、`%unwind-protect`），其余 12 个涉及编译期文档附着/命名槽位/续体穿透动态帧（`LayerBegin`/`LayerEnd`/`zio--assembly-frame`），在保证三面等价与既有契约绿灯前提下保持冻结。

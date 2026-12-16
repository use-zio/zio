# Zio 语法审计

> 审计日期：2026-12-08。范围：`langs/core/src/reader/`、`langs/core/src/special/`、
> `langs/core/src/vm/` 的语法入口；`docs/design/spec/*.org`（04/06/07/10/11 为主，
> 01/05/09/12/13 提供读法与机制条款）；`docs/book/` 的现行手册。
> 本文只记录事实与差异，不新增语言形式；未定项显式标为「开放」。

> **2026-12-15 校正（TASK-8，ADR-096／097／098 切换后的当前树）**：
> - 注册表 `special_form_handler` 现为 **62** 臂（下文 63 是切换前快照）：
>   `defn`／`lambda` 已由 ADR-096 退场，`reexport` 体臂已加入。
> - `DISPATCH_ARMS`（测试手抄列表）与 `SPECIAL_FORMS`（帮助表）均已在 S0 补齐
>   `reexport`（各 62 行）；反向一致性测试从 `special_form_handler` 解析
>   注册臂名并断言注册表↔镜像↔帮助表逐名相等（`(help 'reexport)` 可达）。
> - `docs/plan/status.md` 现由生成器只数分发表，值 **62**（不再是 67）。
> - 逐臂分类与 62 → 18 迁移清单见 [`special-forms-migration.md`](special-forms-migration.md)。

## 0. 口径与计数

- **特殊形式注册表**：`langs/core/src/special/mod.rs` 的 `special_form_handler`
  是唯一分发源，`is_special_form_name` 由同一张表派生。当前注册臂 **62** 个
  （2026-12-08 快照为 63）。镜像列表
  `langs/core/tests/core_special_forms_contract.rs::DISPATCH_ARMS` 与帮助表
  `builtins/query.rs::SPECIAL_FORMS` 现均为 **62**（S0 补 `reexport`）。
- **帮助表缺口**：已清零。
  `core_special_forms_contract.rs::HELP_TABLE_WHITELIST` 是空表；
  `SPECIAL_FORMS` 与注册表逐名相等（含 `reexport`），由
  `registry_dispatch_arms_match_mirror_and_help_table` 反向钉住。此前记录并已
  补行的 8 个机制面名字（`documentation`、`set-documentation`、`update-class`、
  `deflayer`、`with-layers`、`without-layers`、`defassembly`、
  `zio--assembly-frame`）仍在。
- **文档里的数字**：
  - `docs/plan/status.md` 现为 **62**：生成器只统计 `special_form_handler` 的
    `match name` 块。2026-12-08 快照的 67 曾把 `special/mod.rs` 后段非注册的
    match 臂也算进去。
  - `docs/book/07-vm-artifacts-roadmap.org` 与 `docs/book/syntax-reference.org`
    已同步为 **62**（`syntax-reference.org` 清单补入 `reexport`，`07` 章改为 62 → 18／其余 44 项）。
  - ADR-087 原文的 **59** 是采纳时的历史基数。
- **ADR-087 决定 7 冻结 18 个核心特殊形式**：`quote`、`if`、`do`、`let`、`fn`、
  `def`、`set!`、`function`、`flet`、`labels`、`loop`、`recur`、`defmacro`、
  `defsyntax`、`module`、`require`、`export`、`handle`；ADR-088 把 `handle`
  换成 `handler`（`handle` 保留为等义内联语法），总数仍 18。**收敛本身尚未落地**：
  当前 62 个臂全部保留，`R-EVAL-16` 与 07 章均把它记为 v1.0 目标。
- 状态词：
  - `canonical`：在 ADR-087/ADR-088 冻结的 18 名核心内（不代表其余 44 名已删除；另含 `handle` 等义内联）。
  - `implemented+documented`：实现存在，书/规范有对应条款。
  - `implemented-undocumented`：实现存在，书或参考缺条款/帮助行。
  - `documented-unimplemented`：文档写了，实现没有。
  - `duplicate`：与另一形式同义、共用处理器或保留占位。
  - `legacy`：仍可用，但已被决定退役或迁移。

## 1. Reader 形式

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `;`、`;;` 行注释 | R-NOTA-03 | 速查 §2；参考 §表达式与值 | `reader/lexer.rs::tokenize` | implemented+documented |
| #&#124; … &#124;# 可嵌套块注释 | R-NOTA-03 | 速查 §2；参考 §表达式与值 | `reader/lexer.rs`（Block 分支）；`reader/reader.rs` 未终止块错误 | implemented+documented |
| `'x` → `(quote x)` | R-NOTA-06 | 速查 §4；参考 §引用与模板 | `reader/reader.rs::read_from_tokens`（`'` 臂） | implemented+documented |
| `` `x `` → `(quasiquote x)` | R-NOTA-06／07 | 速查 §4；参考 §引用与模板 | `reader/reader.rs`（反引号臂）；`special/data.rs::do_quasiquote` | implemented+documented |
| `,x` → `(unquote x)` | R-NOTA-06／07 | 速查 §4；参考 §引用与模板 | `reader/reader.rs`（`,` 臂） | implemented+documented |
| `,@x` → `(unquote-splicing x)` | R-NOTA-06／07 | 速查 §4；参考 §引用与模板 | `reader/reader.rs`（`,@` 臂） | implemented+documented |
| `( … )` 表 | R-NOTA-01 | 速查 §2；参考 §表达式与值 | `reader/reader.rs`（`(` 帧） | implemented+documented |
| `()`、`'()` 都是 `nil` | R-VAL-02 | 速查 §2；参考 §表达式与值 | `reader/reader.rs`；`value.rs`（空表即 nil） | implemented+documented |
| `(a . b)` 点对 | R-NOTA-10 | 速查 §2／示例 2b；参考 §点对 | `reader/reader.rs`（`Sexp::Dotted`） | implemented+documented |
| `[ … ]` 向量 | R-NOTA-04 | 速查 §2；参考 §表达式与值 | `reader/reader.rs`（`[` 帧 → `Sexp::Vector`） | implemented+documented |
| `#( … )` 向量 | R-NOTA-04 | 速查 §2；参考 §表达式与值 | `reader/reader.rs`（`#` → `(` 臂） | implemented+documented |
| `{ … }` 映射 | R-NOTA-04 | 速查 §2；参考 §表达式与值 | `reader/reader.rs`（`{` 帧；奇数项 `OddMapElements`） | implemented+documented |
| `#{ … }` 集合 | R-NOTA-04 | 速查 §2；参考 §表达式与值 | `reader/reader.rs`（`#` → `{` 臂，展开为 `(set …)`） | implemented+documented |
| `#\a`、`#\space`、`#\newline`、`#\tab` | R-NOTA-09 | 速查 §2；参考 §表达式与值 | `reader/reader.rs`（`#\` 臂） | implemented+documented |
| `"…"` 字符串与五类转义 | R-NOTA-08 | 速查 §2；参考 §表达式与值 | `reader/reader.rs::unescape_string_literal` | implemented+documented |
| 整数（十进制/`0x`/`0b`/`_` 分组/超 `i64` 大整数） | R-NOTA-09；R-NUM-01／03 | 速查 §2／§9；参考 §数值合同 | `reader/reader.rs::parse_number_like`、`classify_integer_literal` | implemented+documented |
| 浮点（含指数） | R-NOTA-09；R-NUM-06 | 速查 §2／§9；参考 §数值合同 | `reader/reader.rs::is_float_syntax` | implemented+documented |
| 有理数 `1/2` | R-NOTA-09；R-NUM-04 | 速查 §2／§9；参考 §数值合同 | `reader/reader.rs::parse_rational_literal` | implemented+documented |
| 复数 `#C(a b)`／`#c(a b)` | R-NOTA-11；R-NUM-02 | 速查 §2／§9；参考 §数值合同 | `reader/reader.rs`（`#C` 臂，实部/虚部校验） | implemented+documented |
| 非有限浮点 `#f(inf)`、`#f(-inf)`、`#f(nan)`、`#f(-nan)` | R-NOTA-04b；R-NUM-06 | 速查 §2／§9；参考 §数值合同 | `reader/reader.rs`（`#f` 臂） | implemented+documented |
| 符号 | R-NOTA-01／02 | 速查 §2；参考 §表达式与值 | `reader/reader.rs::parse_atom`（非数字回落） | implemented+documented |
| 关键字 `:k` | R-NOTA-02 | 速查 §2；参考 §表达式与值 | `reader/reader.rs::parse_atom`（`strip_prefix(':')`） | implemented+documented |
| 命名空间关键字 `::k`、`::alias/k` | R-NOTA-02；R-MOD-13 | 章 1 §1.1、章 4 §4.1.3；参考 §模块（本轮迁入）；速查 §7（本轮补入） | `reader::parse_atom` 读作 `Keyword(":…")`；`module.rs` 的 namespace-keyword 解析；`special/data.rs`、`vm/convert.rs` | implemented+documented（两份参考缺条已在本轮补齐） |
| `#'x` → `(function x)` | R-NOTA-06；R-EVAL-13 | 速查 §3；参考 §绑定 | `reader/reader.rs`（`#'` 臂） | implemented+documented |
| `#tag<params?><delim>…<close>#` 固定词法块 | R-NOTA-14；ADR-090 | 速查 §2；章 6 | `reader/lexer.rs`（`RawBlock`）；`reader/reader.rs::build_raw_block` | implemented+documented |
| `#js"…"`／`#py"…"`／`#c"…"` 外语模块说明符 | R-NOTA-15；R-FFI-11 | 速查 §2；章 6 §6.1 | `reader/reader.rs::foreign_module_tag`、`build_foreign_module` | implemented+documented（Reader 读法；require/:as 消费另算） |
| `#js/`、`#js@`、`#py/`、`#rust/`、`#zig/` 包引用 | R-NOTA-12 | 无 | `reader/reader.rs::is_package_reference`（仅 `read_package_manifest` 启用） | implemented-undocumented（manifest 专用，手册不提） |
| `#"`、`#car` 等未知 `#` dispatch | R-NOTA-11；R-ERR-03 | 速查 §2／示例 11；参考 §错误 | `reader/reader.rs`（`UnknownDispatch`；`#"` 显式拒绝） | implemented+documented |

## 2. 特殊形式（注册表当前 62 个臂；下文表格为 2026-12-08 快照口径）

### 2.1 数据、引用与变异

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `quote` | R-NOTA-06 | 速查 §4；参考 §引用与模板 | `special/data.rs::do_quote` | canonical |
| `quasiquote` | R-NOTA-07；R-MACR-03 | 速查 §4；参考 §引用与模板 | `special/data.rs::do_quasiquote` | implemented+documented（目标迁宏；当前特殊形式） |
| `unquote` | R-NOTA-07；R-MACR-03 | 速查 §4；参考 §引用与模板 | `special/mod.rs::unquote_outside_quasiquote`（仅拒绝） | duplicate（模板外必错的占位臂） |
| `unquote-splicing` | R-NOTA-07；R-MACR-03 | 速查 §4；参考 §引用与模板 | `special/mod.rs::unquote_splicing_outside`（仅拒绝） | duplicate（同上） |
| `set!` | R-EVAL-10（绑定语义相邻）；参考 §绑定 | 速查 §3；参考 §绑定 | `special/data.rs::do_set` | canonical |

### 2.2 定义、函数槽与文档

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `def` | R-EVAL-10 | 速查 §3；参考 §绑定 | `special/bindings.rs::do_def` | canonical |
| `defn` | —（ADR-096 退场） | — | 已不在 `special_form_handler` | removed（2026-12-15 校正） |
| `defun` | R-EVAL-12 | 速查 §3／§5；参考 §函数 | `special/bindings.rs::do_defun` | macro-candidate（ADR-087 D7；与 ADR-096 主面冲突，见迁移计划 O1） |
| `flet` | R-EVAL-14 | 速查 §3／§5；参考 §函数 | `special/bindings.rs::do_flet`、`do_flet_labels` | canonical |
| `labels` | R-EVAL-14 | 速查 §3／§5；参考 §函数 | `special/bindings.rs::do_labels`、`do_flet_labels` | canonical |
| `defvar` | R-EVAL-10 | 速查 §3；参考 §绑定（CL 极性三式） | `special/bindings.rs::do_defvar` | implemented+documented（ADR-088 Fluid 语义仍待） |
| `defparameter` | R-EVAL-10 | 速查 §3；参考 §绑定 | `special/bindings.rs::do_defparameter` | implemented+documented |
| `defconstant` | R-EVAL-10 | 速查 §3；参考 §绑定 | `special/bindings.rs::do_defconstant` | implemented+documented |
| `function` | R-EVAL-13 | 速查 §3；参考 §绑定 | `special/bindings.rs::do_function` | canonical |
| `documentation` | R-ZOS-09；ADR-080 | 参考 §查询与帮助；章 1 文档注释 | `special/doc_forms.rs::do_documentation` | implemented+documented（已有帮助行） |
| `set-documentation` | R-ZOS-09；ADR-080 | 参考 §查询与帮助 | `special/doc_forms.rs::do_set_documentation` | implemented+documented（已有帮助行） |
| `fn` | R-EVAL-11 | 速查 §3／§5；参考 §函数 | `special/bindings.rs::do_fn`；`special/patterns.rs::expand_fn_params` | canonical |
| `lambda` | —（ADR-096 退场） | — | 已不在 `special_form_handler`；`fn` 为唯一匿名函数形 | removed（2026-12-15 校正） |
| `defmacro` | R-MACR-01／06 | 速查 §6；参考 §宏 | `special/bindings.rs::do_defmacro`；`macros.rs` | canonical |
| `defsyntax` | R-MACR-07..11 | 速查 §6；章 4 | `special/bindings.rs::do_defsyntax`；`hygiene.rs` | canonical |

### 2.3 控制、绑定与循环

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `if` | R-EVAL-02 | 速查 §3；参考 §求值次序 | `special/control.rs::do_if` | canonical |
| `do` | R-EVAL-03；R-CTRL-01 | 速查 §3；参考 §求值次序 | `special/control.rs::do_do` | canonical |
| `and` | R-EVAL-04；R-CTRL-03 | 速查 §3；参考 §求值次序 | `special/control.rs::do_and` | implemented+documented（目标迁宏；同名库函数并存） |
| `or` | R-EVAL-04；R-CTRL-03 | 速查 §3；参考 §求值次序 | `special/control.rs::do_or` | implemented+documented（目标迁宏；同名库函数并存） |
| `cond` | R-EVAL-04；R-CTRL-02 | 速查 §3；参考 §求值次序 | `special/control.rs::do_cond` | implemented+documented（目标迁宏） |
| `let` | R-EVAL-05 | 速查 §3；参考 §绑定 | `special/letloop.rs::do_let`；`patterns.rs::expand_let_form` | canonical |
| `let*` | R-EVAL-06 | 速查 §3；参考 §绑定 | `special/letloop.rs::do_let_star` | duplicate（目标降为宏；与 `let` 同族） |
| `loop` | R-EVAL-08／09 | 速查 §3／§5；参考 §求值次序 | `special/letloop.rs::do_loop` | canonical |
| `recur` | R-EVAL-08／09 | 速查 §3／§5；参考 §求值次序 | `special/letloop.rs::do_recur` | canonical |

### 2.4 Multiple Values

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `values` | R-CALL-08 | 速查 §3；参考 §函数 | `special/mvalues.rs::do_values` | implemented+documented（ADR-087 目标降普通函数） |
| `multiple-value-bind` | R-CALL-09 | 速查 §3；参考 §函数 | `special/mvalues.rs::do_multiple_value_bind` | implemented+documented（目标迁宏） |
| `multiple-value-list` | R-CALL-09 | 速查 §3；参考 §函数 | `special/mvalues.rs::do_multiple_value_list` | implemented+documented（目标降普通函数） |
| `nth-value` | R-CALL-09 | 速查 §3；参考 §函数 | `special/mvalues.rs::do_nth_value` | implemented+documented（目标降普通函数） |
| `multiple-value-call` | R-CALL-09 | 速查 §3；参考 §函数 | `special/mvalues.rs::do_multiple_value_call` | implemented+documented（目标迁宏） |

### 2.5 模块

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `module` | R-MOD-01／12／13 | 速查 §7；参考 §模块；章 4 | `special/module_forms.rs::do_module`、`do_module_v1`；`module.rs::parse_declarative_header` | canonical |
| `require` | R-MOD-04／13 | 速查 §7；参考 §模块；章 4 | `special/module_forms.rs::do_require` | canonical |
| `export` | R-MOD-02 | 速查 §7；参考 §模块；章 4 | `special/module_forms.rs::do_export` | canonical |
| `reexport` | R-MOD-13／ADR-098 | 章 4 | `special/module_forms.rs::do_reexport`（体臂仅报头子句拒绝）；`install_reexport` | implemented+documented（S0 补帮助行与镜像） |

模块头的声明式子句（不是独立特殊形式，由 `module` 的 `parse_declarative_header` 解析；全部按字面量读、不求值）：

| 子句 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `(edition 1)` | R-MOD-13 | 章 4 §4.1.2 | `module.rs::parse_declarative_header`（edition） | implemented+documented |
| `(shape cl)` | R-MOD-13；R-PROF-04 | 章 4／章 6 | `module.rs`（shape）；`libs/zio/shape/cl.zio` | implemented+documented（cl Shape 已落地） |
| `(typecheck :off／:warn／:strict)` | R-MOD-13；ADR-093 | 章 4 | `module.rs`（typecheck，默认 `:off`） | implemented+documented（解析与默认值；L2 静态检查是目标） |
| `(safety :strict／:boundary／:trust)` | R-MOD-13；ADR-093 | 章 4 | `module.rs`（safety，默认 `:boundary`） | implemented+documented（同上） |
| `(require [...])` | R-MOD-13 | 章 4 §4.1.2 | `module.rs` 头解析 → `install_require_spec` | implemented+documented |
| `(shadow [...])` | R-MOD-13 | 章 4 | `module.rs`（shadow） | implemented+documented |
| `(export [...])` | R-MOD-02／13 | 章 4 | `module.rs`（export） | implemented+documented |
| `(reexport ...)` | R-MOD-13 | 章 4 | `module.rs`（reexport）；`install_reexport` | implemented+documented |
| `(prelude :none／:exclude [...])` | R-MOD-13；ADR-087 D4 | 章 4 §4.1.2 | `module.rs`（prelude_none／prelude_exclude） | implemented+documented |

### 2.6 ZOS 对象与泛型

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `defclass` | R-ZOS-01／06／10 | 速查 §8；参考 §ZOS；章 5 | `special/zos_forms.rs::do_defclass` | implemented+documented（ADR-087 目标迁宏） |
| `update-class` | R-ZOS-06／10 | 速查 §8；参考 §ZOS；章 5 §5.3 | `special/zos_forms.rs::do_update_class` | implemented+documented（已有帮助行） |
| `defgeneric` | R-ZOS-03 | 速查 §8；参考 §ZOS | `special/zos_forms.rs::do_defgeneric` | implemented+documented（目标迁宏） |
| `defmethod` | R-ZOS-03／07 | 速查 §8；参考 §ZOS | `special/zos_forms.rs::do_defmethod` | implemented+documented（目标迁宏） |
| `call-next-method` | R-ZOS-03 | 速查 §8；参考 §ZOS | `special/zos_forms.rs::do_call_next_method` | implemented+documented（目标迁宏） |
| `defpackage` | R-MOD-10；R-MOD-13 | 速查 §8；参考 §符号 Package；章 4 | `special/zos_forms.rs::do_defpackage` | legacy（ADR-087 决定 4 移出核心；当前仍可用） |

### 2.7 动态 Layer 与装配

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `deflayer` | R-ZOS-10；ADR-089 §2 | 速查 §3.1 名单；章 5 §5.4 | `special/layer_forms.rs::do_deflayer` | implemented+documented（已有帮助行；不在 18 名单，去向开放） |
| `with-layers` | R-ZOS-10；ADR-089 §2 | 速查 §3.1 名单；章 5 §5.4 | `special/layer_forms.rs::do_with_layers` | implemented+documented（已有帮助行） |
| `without-layers` | R-ZOS-10；ADR-089 §2 | 速查 §3.1 名单；章 5 §5.4 | `special/layer_forms.rs::do_without_layers` | implemented+documented（已有帮助行） |
| `defassembly` | R-ZOS-10；ADR-089 §2.3 | 速查 §3.1 名单；章 5 §5.4；章 6 | `special/mod.rs`（VM-only 臂）；`vm/assembly.rs` | implemented+documented（仅指令 VM；已有帮助行，标注为编译面机制面） |
| `zio--assembly-frame` | R-ZOS-10；ADR-089 §2.3 | 速查 §3.1 名单；章 5 | `special/mod.rs`（VM-only 臂）；`assets/std/core.zio::with-assembly` 生成 | implemented+documented（内部头，不供直接书写；已有帮助行，标注为内部帧头） |

### 2.8 条件、重启与清理

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `try` | R-ERR-05；R-ERR-08 | 速查 §9；参考 §错误 | `special/zos_forms.rs::do_try`、`parse_catch_clause` | implemented+documented（ADR-087 目标宏化） |
| `try` 子句 `(catch type e body…)`／`(finally body…)` | R-ERR-05 | 速查 §9；参考 §错误 | `special/zos_forms.rs::parse_catch_clause`、`do_try` | implemented+documented（子句标记，不是独立特殊形式） |
| `with-handlers` | R-ERR-06 | 速查 §9；参考 §condition | `special/condition.rs::do_with_handlers` | implemented+documented（旧同步面；ADR-088 目标 `handler`） |
| `restart-case` | R-ERR-06 | 速查 §9；参考 §condition | `special/condition.rs::do_restart_case` | implemented+documented（目标宏化） |
| `invoke-restart` | R-ERR-06 | 速查 §9；参考 §condition | `special/condition.rs::do_invoke_restart` | implemented+documented（目标降普通函数） |
| `find-restart` | R-ERR-06 | 速查 §9；参考 §condition | `special/condition.rs::do_find_restart` | implemented+documented（目标降普通函数） |
| `unwind-protect` | R-ERR-07；R-CTRL-06 | 速查 §9；参考 §condition | `special/condition.rs::do_unwind_protect` | implemented+documented（目标宏化） |
| `condition?` | R-ERR-06 | 参考 §condition | `special/condition.rs::do_condition_q` | implemented+documented（目标降普通函数） |
| `signal-condition!` | R-ERR-06；R-ERR-09 | 速查 §9；参考 §condition | `special/condition.rs::do_signal_condition` | legacy（ADR-087/088 目标 `signal`；`signal` 已作内置函数注册） |
| `error!` | R-ERR-06；R-ERR-08 | 速查 §9；参考 §错误 | `special/condition.rs::do_error_bang` | legacy（ADR-087 目标退役，改用 `error`；两者当前并存） |

### 2.9 VM 专属控制与效应面

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `call-cc` | R-CTRL-05；R-ERR-04 | 速查 §9；参考 §续体 | `special/mod.rs`（AST 拒绝）；`vm/engine.rs`（CallCC） | implemented+documented（仅指令 VM；ADR-087 目标降普通函数） |
| `dynamic-wind` | R-CTRL-05／06 | 速查 §9；参考 §续体 | `special/mod.rs`（AST 拒绝）；`vm/engine.rs`（DynamicWind/End） | implemented+documented（仅指令 VM；目标降普通函数） |
| `%with-extent` | R-CTRL-08／09；ADR-088 §5.1 | 速查 §3.1 名单；章 3 §3.3.2 | `special/mod.rs`（AST 拒绝）；`vm/engine.rs`（WithExtent） | implemented+documented（内部原语，`%` 前缀） |
| `perform` | R-CTRL-05／08 | 速查 §3.1 名单；章 3 §3.2 | `special/mod.rs`（AST 拒绝）；`vm/engine.rs`（Perform）；`builtins/collections.rs` 另注册普通函数 `perform` | implemented+documented（VM-only 特殊臂 + 普通函数两处入口） |
| `handle` | R-CTRL-08／09；R-ERR-08 | 速查 §3.1 名单；章 3 §3.2.1 | `special/mod.rs`（AST 拒绝）；`vm/convert.rs`／`vm/engine.rs` | duplicate（`handler` 的等义内联语法；仅指令 VM） |
| `handler` | R-CTRL-09；ADR-088 §1 | 速查 §3.1 名单；章 3 §3.2.4 | `special/mod.rs`（AST 拒绝）；`vm/convert.rs::Instruction::Handler` | canonical（第 18 名；仅指令 VM） |
| `handler` 子句标记 `&result`／`&else`／`&shallow`／`&once`／`&state`；`handle` 的 `:on`／`:return`／`:options` | R-CTRL-09 | 章 3 §3.2 | `vm/convert.rs::Instruction::Handler`；`vm/engine.rs` | implemented+documented（`&state` 完整面与四级路径仍属目标） |

## 3. 宏层语法形式（`langs/core/assets/std/core.zio` 与库）

这些不是特殊形式；头位先查特殊形式表，未命中才进入宏展开。列在此处是为了让「书中写的语法」都有实现锚点。

| 形式 | 规范条款 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| `when`、`unless` | ADR-087 D7（宏化方向） | 速查 §3；参考 §求值次序 | `core.zio` `defsyntax when`／`unless` | implemented+documented |
| `case` | —（`cond` 的宏层补充） | 速查 §3；参考 §求值次序 | `core.zio` `defmacro case` | implemented+documented |
| `cond->`、`cond->>` | — | 速查 §3；参考 §求值次序 | `core.zio` `defsyntax cond->`／`cond->>` | implemented+documented |
| `->`、`->>` | ADR-087 D1（`(call f)` 调值槽） | 章 2 §2.2 | `core.zio` `defsyntax ->`／`->>` | implemented+documented |
| `as->` | — | 无 | `core.zio` `defsyntax as->` | implemented-undocumented |
| `when-let`、`if-let` | — | 无 | `core.zio` `defsyntax when-let`／`if-let` | implemented-undocumented |
| `dotimes` | — | 无 | `core.zio` `defsyntax dotimes` | implemented-undocumented |
| `dolist` | —（`zio/shape/cl` 方言宏） | 章 6 §6.4（CL 形状） | `libs/zio/shape/cl.zio` `defsyntax dolist` | implemented+documented（Shape 面） |
| `letfn` | —（ADR-096 S5 退场） | — | 已不在 `core.zio`；`call_surface_contract::s5_retired_letfn_is_refused` 钉住拒绝 | removed（2026-12-15 校正） |
| `defstruct` | — | 无 | `core.zio` `defmacro defstruct` | implemented-undocumented |
| `delay`、`cons-stream` | — | SICP 导读 | `core.zio` `defsyntax delay`、`cons-stream` | implemented+documented（导读） |
| `with-syntax` | R-ZOS-10（ADR-089 编译期装配） | 章 5 §5.4；章 6 | `core.zio` `defmacro with-syntax` | implemented+documented |
| `with-assembly` | R-ZOS-10（ADR-089 §2.3） | 章 5 §5.4；章 6 | `core.zio` `defmacro with-assembly` → `zio--assembly-frame` | implemented+documented（仅指令 VM） |
| `deftype`、`the` | ADR-093 D1／D3 | 参考 §类型代数与声明（本轮迁入）；速查 §8 | `core.zio` `defmacro deftype`、`the` | implemented+documented（原只在已删除的总纲，本轮迁入） |
| 类型代数 `Or`／`And`／`Not`／`?`／`OneOf`／`Vector`／`List`／`Set`／`Map`／`Tuple`／`MapShape`／`Fn`／`Where` | ADR-093 D2 | 参考 §类型代数与声明（本轮迁入）；速查 §8 | `core.zio` `defmacro` 族；`builtins/types.rs::type?`、`check-type` | implemented+documented（同上） |
| `defprotocol`、`extend-protocol` | ADR-093 D2 | 章 5 §5.x | `core.zio` `defmacro defprotocol`、`extend-protocol`；`builtins/protocols.rs::satisfies?` | implemented+documented |
| `.`、`.!`、点链、`#'.method` | R-FFI-11 | 章 6 §6.2；速查示例 2d | `core.zio` `core--dot`、`.!`、`core--dot-fnref` | implemented+documented |
| `with-file`、`with-open` | R-LIB-15（待落地目标）；ADR-091 | 章 3 §3.3.2／§3.2.5 | `libs/zio/io.zio` `defmacro with-file`、`with-open` | implemented+documented（库宏，非核心） |
| `with-lock`、`with-transaction` | R-CTRL-08（目标） | 章 3 §3.3.2 表 | 无定义 | documented-unimplemented（只在默认值表被提及） |
| `binding`（Fluid） | R-CTRL-08／09（目标） | 章 3 §3.3.3 | 无定义 | documented-unimplemented（目标，章内已标 M1 S4） |
| `block`／`return-from`／`generator`／`yield`／`await` | R-CTRL-08（目标） | 章 3 §3.4.2 | 无定义 | documented-unimplemented（目标，章内已标宏化目标） |

## 4. 操作条款（求值、分派、错误与模块）

| 条款 | 规范 | 书中位置 | 实现锚点 | 状态 |
|---|---|---|---|---|
| 真值性：仅 `nil` 与 `false` 为假 | R-EVAL-01 | 速查 §2；参考 §表达式 | `value.rs::is_truthy` | implemented+documented |
| `if` 恰 2/3 操作数，未取分支不求值 | R-EVAL-02 | 速查 §3；参考 §求值次序 | `special/control.rs::do_if` | implemented+documented |
| `do` 是唯一序列形式；无 `begin`/`progn` | R-EVAL-03；R-CTRL-01 | 速查 §3；参考 §求值次序 | `special/control.rs::do_do`；注册表无 `begin`/`progn` | implemented+documented |
| `and`／`or` 短路；`(and)`=true、`(or)`=nil | R-EVAL-04；R-CTRL-03 | 速查 §3；参考 §求值次序 | `special/control.rs::do_and`／`do_or` | implemented+documented |
| `cond` 列表子句、`else` 无条件、无命中 nil | R-EVAL-04；R-CTRL-02 | 速查 §3；参考 §求值次序 | `special/control.rs::do_cond` | implemented+documented |
| `let` 并行绑定、全部 init 在外层求值 | R-EVAL-05 | 速查 §3；参考 §绑定 | `special/letloop.rs::do_let` | implemented+documented |
| `let*` 顺序绑定 | R-EVAL-06 | 速查 §3；参考 §绑定 | `special/letloop.rs::do_let_star` | implemented+documented |
| 绑定形态判别：首元素为表则 grouped，否则扁平 | （未单列条款） | 速查 §3 只列形态 | `special/mod.rs::binding_pairs` | implemented-undocumented（判别规则未写进书） |
| `loop` 并行入口、body 单表达式、`recur` 仅尾位 | R-EVAL-08 | 速查 §3／§5；参考 §求值次序 | `special/letloop.rs::do_loop`／`do_recur` | implemented+documented |
| 尾调用只允许函数真实尾位；loop 内部尾位不算 | R-EVAL-09 | 参考 §求值次序；章 3 §3.1.2 | `assets/compiler/compiler.zio`（`:real-tail`）；`vm/engine.rs` | implemented+documented |
| 头位严格 Lisp-2：只查函数槽，永不回退值槽 | R-EVAL-14；R-CALL-02 | 速查 §3；参考 §绑定；章 2 | `eval.rs::eval_head`；`vm/engine.rs` 头位解析；错误 `HeadValueHint` | implemented+documented |
| 头位四形态：符号／`fn`／`lambda`／关键字 | ADR-087 D1 | 速查 §3；参考 §绑定 | `eval.rs::eval_head`；`special::is_special_form_name` 前置 | implemented+documented |
| `function`／`#'` 只读函数槽；特殊形式名给提示 | R-EVAL-13 | 速查 §3；参考 §绑定 | `special/bindings.rs::do_function` | implemented+documented |
| `defn`／`defun` 写函数槽；`set!` 拒绝函数槽名 | R-EVAL-12 | 速查 §3；参考 §绑定 | `special/bindings.rs`；`special/data.rs::do_set` | implemented+documented |
| pending 绑定与 `UninitializedBinding`（作用域内） | R-EVAL-10；ADR-062 | 参考 §绑定 | `env.rs`；`special/bindings.rs`；三面 `uninitialized_binding_contract.rs` | implemented+documented |
| `defvar` 不重求值；`defparameter` 重置；`defconstant` 异值拒绝 | R-EVAL-10 | 速查 §3；参考 §绑定 | `special/bindings.rs::do_defvar`／`do_defparameter`／`do_defconstant` | implemented+documented |
| Multiple Values 返回协议与单值上下文 | R-CALL-08／09 | 速查 §3；参考 §函数 | `special/mvalues.rs`；`mvalues.rs` | implemented+documented |
| 宏在求值/编译前展开；`macroexpand` 不下降子式 | R-MACR-02／04 | 速查 §6；参考 §宏 | `macros.rs::try_expand_by_name`；`builtins/macroexpand.rs` | implemented+documented |
| 宏展开无深度/工作量上限（已知风险） | R-MACR-05（未定义·风险） | 速查 §6 只讲用法 | `macros.rs`（无深度参数） | implemented+documented（风险条款明确标未定义） |
| `defmacro` L0 非卫生；`defsyntax` 卫生 | R-MACR-01／06..11 | 速查 §6；参考 §宏；章 4 | `macros.rs`；`hygiene.rs`；`syntax.rs` | implemented+documented |
| `handler` 一律按书写正序匹配、类选择器在建保护体前预解析 | R-ERR-05／09；ADR-088 | 速查 §9；参考 §错误；章 3 | `special/zos_forms.rs::do_try`；`vm/engine.rs` 装配 | implemented+documented |
| 具名 catch 类别冻结表（十项） | R-ERR-05 | 速查 §9；参考 §错误 | `special/zos_forms.rs` 类别表；三面合同 | implemented+documented |
| `RestartRequested` 不被 `catch` 拦截 | R-ERR-05／06 | 速查 §9；参考 §错误 | `special/condition.rs`；`condition_restart_contract.rs` | implemented+documented |
| `unwind-protect` 全路径清理、原错误优先 | R-ERR-07；R-CTRL-06 | 速查 §9；参考 §condition | `special/condition.rs::do_unwind_protect` | implemented+documented |
| `dynamic-wind` 重入/逃逸配对 | R-CTRL-06；ADR-063 | 参考 §续体；章 3 §3.3.1 | `vm/engine.rs`；`dynamic_wind_contract.rs` | implemented+documented |
| `call-cc`／`dynamic-wind`／`perform`／`handle`／`handler`／`%with-extent` 仅指令 VM，AST 面类型化拒绝 | R-CTRL-05；ADR-021 | 速查 §3.1 后注；参考 §续体 | `special/mod.rs` 拒绝臂 | implemented+documented |
| `defassembly`／`zio--assembly-frame` 仅指令 VM | R-ZOS-10；ADR-089 §2.3 | 速查 §3.1 后注；章 5 | `special/mod.rs`；`vm/assembly.rs` | implemented+documented |
| 模块重注册：v1 正式运行拒绝，开发模式/装载器例外 | R-MOD-01；R-MOD-13 | 参考 §模块；章 4 | `eval.rs::begin_module_definition`；`module.rs` | implemented+documented |
| 导出面 = `:export` ∪ body `(export …)`；只导自有绑定 | R-MOD-02 | 速查 §7；参考 §模块 | `special/module_forms.rs::do_module`／`do_export`；`module.rs::validate_exports` | implemented+documented |
| 文件模块两种导出形态等价 | R-MOD-03 | 参考 §模块 | `bootstrap.rs` loader 复用自注册模块 | implemented+documented |
| `require` `:refer`／`:as`／`:rename`；`:as` 不导裸名 | R-MOD-04／13 | 速查 §7；参考 §模块 | `special/module_forms.rs::do_require` | implemented+documented |
| 导入冲突类型化，不静默遮蔽 | R-MOD-05 | 速查 §7；参考 §模块 | `env.rs::set_imported` | implemented+documented |
| 限定名按最后 `/` 切成员；只解析已 require 的模块 | R-MOD-06／13 | 速查 §7；参考 §模块 | `special/module_forms.rs::resolve_qualified*` | implemented+documented |
| 循环依赖拒绝（模块内自引用 + 文件路径栈） | R-MOD-07 | 参考 §模块 | `module.rs::begin_loading`；`ensure_module_loaded` | implemented+documented |
| 模块路径 `a/b/c.zio`、根序与 canonicalize 边界 | R-MOD-08 | 参考 §模块 | `bootstrap.rs::resolve_with_io`；`cli/src/main.rs::language_roots` | implemented+documented |
| `load` 是文本拼接、每次重求值；`require` 是隔离 + 缓存 | R-MOD-09；R-LIB-11 | 参考 §模块／§I/O | `builtins/io.rs::do_load` | implemented+documented |
| 内联 module 三面等价（AST/meta/VM） | R-MOD-12 | 参考 §模块 | `vm/engine.rs::Instruction::Module`（已实现）；`module_contract.rs` 三面 | implemented+documented（**规范 R-MOD-12 仍写 VM 缺该指令处理，条款已过期**） |
| `defpackage` 包与模块分离 | R-MOD-10 | 速查 §8；参考 §符号 Package | `special/zos_forms.rs::do_defpackage`；包内建 | legacy（v1 移出核心） |
| 脚本默认能力集为空；`--grant` 按位授予 | R-MOD-11；R-PROF-01 | 参考 §模块；章 6 | `cli/src/main.rs` 授予结构 | implemented+documented |
| Reader 嵌套上限 4096；所有读错误类型化 | R-NOTA-05；R-ERR-03 | 速查 §2；参考 §错误 | `reader/reader.rs::MAX_NESTING`；`error.rs::ReaderError` | implemented+documented |
| 错误文本 `Error: <message> at line L, col C`；宏展开错误归调用点 | R-ERR-01／02 | 速查 §2；参考 §错误 | `error.rs`；`macro_hygiene_contract.rs` | implemented+documented |

### 4.1 目标态条款（不得当作当前面）

| 条款 | 规范 | 现状 | 状态 |
|---|---|---|---|
| 62 → 18 核心特殊形式收敛 | R-EVAL-16；ADR-087 D7 | 62 个臂全部保留（2026-12-15 计数）；`ADOPTED_RESERVED` 钉住 19 个保留头（18 核心 + `handle` 内联）；迁移清单见 `special-forms-migration.md` | documented-unimplemented |
| 错误即 ZOS 条件、`try`/`catch`/`finally` 全宏化、退役 `error!`/`*error*` | R-ERR-08 | `try` 仍是特殊形式；`error!` 仍注册；类选择器与正序匹配已实现（R-ERR-09） | documented-unimplemented（部分实现） |
| `binding`（Fluid 动态变量） | R-CTRL-08／09 | 无 `binding` 定义；`defvar`/`defparameter` 已实现 | documented-unimplemented |
| `with-lock`／`with-transaction` | R-CTRL-08 | 无定义；`with-file`/`with-open` 已实现 | documented-unimplemented |
| `block`／`return-from`／`generator`／`yield`／`await` | R-CTRL-08 | 无定义；提前退出仍靠 `if`、续体或条件 | documented-unimplemented |
| `defpackage` 及 `package-*` 移出核心 | R-MOD-13 | 仍注册、可用 | legacy |
| `lambda` 迁 `zio/shape/cl` | ADR-087 D7；R-EVAL-16 | 已按 ADR-096 S2 从核心表面退场（不提供 Shape 兜底）；`fn` 为唯一匿名函数形 | 已完成（2026-12-15 校正） |
| ADR-088 四级执行路径与 `&state` 完整面 | R-CTRL-09 | `handler`/`&result`/`&shallow`/`&once`/局部 `resume` 已实测；`&state` 基本面与四级快路径仍有目标项 | implemented+documented（部分实现） |
| 错误分类学（六类层级） | OPEN-ERR-A | 仅提案，未裁决 | 开放（未定义） |
| 宏展开深度/工作量上限 | R-MACR-05 | 无上限，已知风险 | 开放（未定义） |

已废止或已修复的条款不重复计入当前面：R-EVAL-07（let/let* 文档偏差已废止）、
FIX-EVAL-1（编译面尾调用已修）、FIX-MOD-1（文件模块导出已修）、
FIX-ERR-1（catch 未知类别三面已修复）、R-MOD-12 的“VM 缺 `[:module]`”已过期。


## 5. 发现

### 5.1 完整性缺口

1. **`status.md` 的 62 与镜像已对齐**：生成器 `count-special-forms` 只统计
   `special_form_handler` 的 `match name` 块，`status.md` 为 **62**（2026-12-08
   快照的 67 是历史假象）。S0 已把 `DISPATCH_ARMS` 与 `SPECIAL_FORMS` 补到 62，
   并新增 `registry_dispatch_arms_match_mirror_and_help_table` 从源解析注册臂名
   做三方一致性断言，注册表／镜像／帮助表漂移不再静默。
2. **18 核心收敛没有落地**：62 → 18 仍是目标（R-EVAL-16「已裁决·落地中」）。
   `handle`／`handler` 同时保留，`defun`、`let*`、`cond`、`try`、`and`、`or`、
   `defclass`／`defgeneric`／`defmethod`、`defvar` 族等尚未迁宏或降为函数。
   书/规范不能把 18 名当成当前封闭表；ADR-087 的 59 是采纳时的历史基数，
   `defn`／`lambda` 已在 ADR-096 退场（63 → 61 + `reexport` = 62）。
3. **参考仍未覆盖全部机制面**：`documentation`／`set-documentation` 与
   `update-class` 在参考有段落，但 `deflayer`／`with-layers`／`without-layers`／
   `defassembly`／`zio--assembly-frame` 在两份参考都没有专节；`handler`／
   `perform`／`handle` 的现行语义只在章 3。这些是「实现+章内文档」而非
   「参考完整」。
4. **类型代数与命名空间关键字原先只写在章/总纲**：`deftype`、`the`、`Or`/`And`/
   `Not`/`?`/`OneOf`/`Vector`/`List`/`Set`/`Map`/`Tuple`/`MapShape`/`Fn`/`Where`
   与 `::foo`/`::alias/foo` 已在实现和章节中实测；本轮已迁入参考与速查，
   缺口消除（记录在此以便追溯）。
5. **`with-lock`／`with-transaction` 曾是 documented-unimplemented**：章 3 §3.3.2
   的“当前已实测可用”表曾把它们与 `with-open` 并列为 `:cleanup :once`／
   `:reentry :deny` 默认，但 `libs/` 没有任何 `with-lock`／`with-transaction`
   定义；只有 `libs/zio/io.zio` 的 `with-file`／`with-open`。本轮已把该行收窄，
   审计保留这条差异记录。
6. **规范 R-MOD-12 已过期**：它写“VM 执行器无 `[:module]` 指令处理、内联 module
   在 VM 面静默失效”；`vm/engine.rs` 已有 `Instruction::Module` 与
   `exec_module_meta`，`module_contract.rs` 以三面等价钉住。条款需要更新为已修复。
7. **`#js/` 包引用是 manifest-only 且无文档**：`is_package_reference` 只在
   `read_package_manifest` 启用；普通脚本里 `#js/...` 仍按未知 dispatch 拒绝。
   这是有意收窄，但两份参考都没写。
8. **`catch`／`finally` 不是形式**：它们只是 `try` 的子句标记；`special/mod.rs`
   的 `reserve` 跳过清单里出现 `"catch"`，容易让读者以为存在独立 `catch` 特殊形式。
   参考的 `try` 段应始终称“子句”。

### 5.2 冗余别名与双入口

| 别名/双入口 | 事实 | 建议 |
|---|---|---|
| `defn` ≡ `defun` | 两个独立注册臂，共用 `set_fn` 与三态参数判别 | 保留为永久别名；收敛时只留一个宏入口，另一个转发 |
| `fn` ≡ `lambda` | 两个注册臂共用 `do_fn` | 同上；`lambda` 按 ADR-087 迁 `zio/shape/cl`，核心头位继续接受 |
| `unquote`／`unquote-splicing` | 只作模板外拒绝的占位臂，永不出值 | 文档明确“仅保留名字用于类型化拒绝” |
| `handle` ≡ `handler` 内联 | `handle body clause…` 与 `handler clause…` 同一语义；`with-handler` 是普通函数 | 保留 `handle` 为内联糖；在速查表并排列出三者 |
| `perform` 两入口 | VM-only 特殊臂 + `builtins/collections.rs` 普通函数 `perform` | 收敛时应只留普通函数；特殊臂随 VM 文法迁移 |
| `error!` vs `error` | `error!` 是特殊形式；`error` 是内置函数（`do_error_fn`）；`signal-condition!` vs `signal` 同理 | 按 R-ERR-08 退役 `error!`/`signal-condition!`，文档暂标 legacy |
| `and`/`or` 特殊形式与库函数 | 头位永远走特殊形式；`#'and`/`#'or` 得非短路函数 | 已文档化，保留 |
| `defpackage` 与模块 | 两套设施；v1 退役包系列 | 标 legacy，不新增包语法 |

### 5.3 不一致与易错点

1. **数字**：67（status）／63（实现、速查与已修正的 07 章）／59（ADR-087 原文）／18（目标）。
   现行实现以 63 为准；07 章的 59/57/41 已在本轮改为 63/63/45，ADR-087 的 59
   保留为历史引文并应注明“采纳时基数”。
2. **命名**：`condition?`（问号后缀）、`signal-condition!`／`error!`（感叹号后缀）、
   `%with-extent`（内部 `%`）、`zio--assembly-frame`（内部 `--`）与普通 kebab-case
   混用。前三个是公开面，后两个是机制面；速查已注明内部头不供直接书写。
3. **求值顺序**：
   - `let`/`loop` 的 init 在外层求值，`let*` 顺序；已一致。
   - 映射字面量“每对键先于值，对间不保证”；书与参考一致。
   - `try` 的 catch 选择器在保护体之前解析（类选择器）；参考已写，速查只写
     “按书写顺序”，未说明预解析时机。
   - `binding_pairs` 的 grouped/flat 判别（首元素是否为表）未写进书；`(let ([a b] v))`
     与 `(let ((x 1)))` 走不同分支，属于读者可见的隐含规则。
4. **效应面两代并存**：S1/S2 的 `handle … (:on op params k …)` 与 ADR-088 的
   `handler`／`with-handler`／`handle` 内联语法同时在树内；章 3 已分节标注，
   但速查只有一行“仅指令 VM”。读者无法从速查判断该写哪一代。
5. **`with-lock`／`with-transaction`**：见 5.1 第 5 条；这是唯一一处
   “书里说当前可用、实现没有”的资源宏。
6. **模块重注册**：R-MOD-01 说正式运行拒绝，R-MOD-12 仍描述旧“替换即刻可见”；
   参考已按 v1 写，规范 10 章内部两节口径不完全一致（R-MOD-12 的“注册语义”
   段落后于 R-MOD-01 的收窄）。

### 5.4 文档-实现对照结论

- 书中**没有**发现凭空发明的特殊形式；速查的 62 名清单（已补 `reexport`）与实现逐名一致，
  对应 62 个注册臂（见 §0 校正）；迁移清单见 `special-forms-migration.md`。
- 书中把 `when`/`unless`/`case`/`cond->`/`with-assembly` 等宏层形式写成语法是准确的，均有 `core.zio` 定义；`letfn` 已按 ADR-096 退场（2026-12-15 校正）。
- 唯一“当前可用”误标是章 3 §3.3.2 的 `with-lock`／`with-transaction`。
- 目标态形式（`binding`、`block`/`return-from`、`generator`/`yield`、`await`、
  `error!` 退役、18 名收敛）都在章内标为目标，不是静默断言；审计表同样标
  `documented-unimplemented` 或 `legacy`。

## 6. 开放项（不假装已定）

1. 18 核心收敛后 `deflayer`／`with-layers`／`without-layers`／`defassembly` 的
   归属：ADR-087 的 18 名不含它们，ADR-089 又把 Layer/Assembly 作为正式面。
   是保留为特殊形式、降为宏，还是进入 Shape/装配层，尚无条文裁决。
2. `handler` 成为唯一效应核心后，`handle` 内联语法与 `with-handlers` 旧同步面的
   退役时点：ADR-088 只给方向，未给删除版本。
3. `defpackage` 与 11 个 `package-*` 函数的退役版本（R-MOD-13 只说“移出核心”）。
4. `%with-extent` 的内部名是否在 v1 公开为 `with-extent`；当前只有 `%` 前缀形态。
5. `#js/` 包引用是否只服务 manifest，还是普通源码也应接受；当前实现是前者。
6. 宏展开深度/工作量上限（R-MACR-05 明确“待裁决”）。

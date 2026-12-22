---
id: TASK-28
title: 统一括号规则、参数表约束、控制体与标准库语法表面
status: Done
assignee: []
created_date: '2026-12-22T02:02:00Z'
labels:
  - syntax
  - stdlib
  - convergence
  - edition-1
dependencies:
  - TASK-26
references:
  - docs/design/adrs.org
  - docs/design/spec/04-evaluation.org
  - docs/design/spec/05-callables.org
  - docs/design/spec/07-control.org
  - docs/design/spec/09-objects-zos.org
  - docs/design/spec/10-modules.org
  - docs/design/spec/12-stdlib.org
  - docs/design/spec/13-ffi-embed.org
  - docs/book/syntax-reference.org
  - docs/book/language-reference.org
priority: high
type: task
ordinal: 280
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
收敛核心语法与标准库表面的风格割裂和微妙语义陷阱，确保整门语言遵循同一套简洁一致的心智模型：

1. **统一 `(...)` 与 `[...]` 分工原则**：
   - 确立清晰边界：`[...]` 仅用于 Vector 数据字面量、序列解构模式与声明式列表数据；所有**参数表与变量绑定节**统一 `(...)` 成对或列表形态，收口残留的方括号参数/绑定：`defmacro`、`handler` 操作子句、`defgeneric`、`restart-case`、`binding`、`with-file`。
   - 序列解构模式中的剩余项标记从已清退的裸 `&`（`[a b & rest]`）统一为 `&rest`（`[a b &rest rest]`），消除与 ADR-002 的规则冲突。
2. **参数表与控制体收敛**：
   - 在单参数表中**禁止 `&optional` 与 `&key` 同表混用**（定义期类型化拒绝），彻底消除 Zio 高频关键字枚举值作为可选位置实参传入时被误判进入键区的 CL 经典陷阱（修订 `R-CALL-07`）。
   - 将 `defmacro` 正式纳入 `R-CALL-05` 参数表条款口径，明确是否支持多分支及解构。
   - 允许 `loop` 与 `defmethod` 接受多表达式隐式 `do` 函数体，与 `let`/`let*`/`fn`/`defun`/`flet`/`labels`/`cond` 保持一致。
3. **标准库与内省/FFI 表面一致性对齐**：
   - 评估并统一 `map` 与 `filter`/`take`/`drop` 的集合保型契约（`R-LIB-06`），或将差异明确写入稳定合同与文档。
   - 统一 `nth` 对 List 与 Vector 的越界策略（消除 `R-LIB-04` 对 Vector 报错、对 List 返回 `nil` 的割裂）。
   - 消除 `str-join` 的二义变参重载（`R-LIB-08`），拆清 `(str-join sep coll)` 与 `(str ...)` 的职责边界。
   - 清理 `describe-symbol` / `module-exports` 对模块名的旧点分关键字查询习惯（`:demo.math` → 统一 `/` 路径表达）。
   - 推进 `js/` 双家族（Browser WASM vs Native QuickJS）的签名冲突收敛方案（将 target 专属底层入口迁出通用 `js/`，统一对外走 `#!js"..."` + `.` 互操作协议）。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 全部绑定/参数表形式（`defmacro`/`handler`/`defgeneric`/`restart-case`/`binding`/`with-file`）统一采用 `(...)` 规则，序列解构清退裸 `&` 改为 `&rest`
- [ ] #2 单参数表禁止 `&optional` 与 `&key` 混用并补齐定义期拒绝合同测试；`loop` 与 `defmethod` 支持多表达式体
- [ ] #3 `R-LIB-04`/`06`/`08`（`nth`/`map`/`str-join`）与模块内省查询接口完成一致性裁决、规范更新与合同对齐
- [ ] #4 `js/` 双家族签名冲突给出收敛方案并登记于 `docs/design/ffi.org` 与 `13-ffi-embed.org`
<!-- AC:END -->

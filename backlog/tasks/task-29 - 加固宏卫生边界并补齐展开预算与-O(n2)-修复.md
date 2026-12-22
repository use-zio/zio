---
id: TASK-29
title: 加固宏卫生边界并补齐展开预算与 O(n^2) 退化修复
status: Done
assignee: []
created_date: '2026-12-22T02:02:00Z'
labels:
  - macros
  - stability
  - security
  - performance
dependencies:
  - TASK-26
  - TASK-27
references:
  - docs/design/adrs.org
  - docs/design/spec/06-macros.org
  - docs/design/spec/10-modules.org
  - docs/design/eval-pipeline.org
  - langs/core/src/hygiene.rs
  - langs/core/src/macros.rs
  - langs/core/src/builtins/macroexpand.rs
  - langs/core/assets/interpreter/expand.zio
priority: high
type: task
ordinal: 290
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
消除当前宏系统在扩展能力、跨 Edition 演进与沙箱稳定性上的核心短板（ADR-004、ADR-026、R-MACR-05/08/09）：

1. **`defsyntax` 真正的定义处自由引用卫生（Referential Transparency）**：
   - 在 Syntax Object 绑定上下文中补齐定义模块与定义 Edition 锚点，使 `defsyntax` 模板内的自由标识符严格按**定义模块 + 定义 Edition** 解析，不再受调用点同名绑定、`(prelude :none)` 或不同 Edition 劫持。
   - 同步将 `defsyntax` 展开期错误的主 span 归位到**调用点**，并在结构化诊断中保留完整宏展开链与宏定义位作为次级上下文。
2. **宏展开深度与工作量预算（封堵沙箱 DoS 入口）**：
   - 按 ADR-004 与 `eval-pipeline.org` 要求，在 `macros.rs`、`macroexpand.rs` 及自举 `expand.zio` 中引入显式展开深度上限与展开燃料/步数预算，超限时返回类型化 `ZIO-E005` / `ZIO-E011` 错误，不再依赖外部 `--timeout-ms` 硬杀。
3. **消除 O(n²) 递归展开退化与修复自引用分裂**：
   - 定位并消除递归宏展开耗时随深度呈平方级增长（`deep 2000` 约 27s）的重复拷贝/重遍历瓶颈。
   - 统一立即自引用宏在求值路径（返回原 form）与 `macroexpand` 路径（死循环）之间的分裂行为，统一受展开深度/燃料上限类型化拒绝。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 `defsyntax` 自由标识符跨模块、`(prelude :none)` 与跨 Edition 均按定义处卫生解析，新增专项合同测试通过
- [ ] #2 `defsyntax` 展开期错误主 span 指向调用点并携带展开链，`R-MACR-08`/`09` 与实现完全对齐
- [ ] #3 展开器落地独立展开深度上限与燃料预算，立即自引用宏在求值与 `macroexpand` 路径行为一致且确定性拒绝
- [ ] #4 修复递归宏展开 O(n²) 退化（`deep 2000` 在 release profile 下从 27s 级降至毫秒/亚秒级并记录实测基准）
<!-- AC:END -->

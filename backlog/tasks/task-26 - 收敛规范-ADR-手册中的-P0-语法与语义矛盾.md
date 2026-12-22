---
id: TASK-26
title: 收敛规范、ADR 与手册中的 P0 语法与语义矛盾
status: Done
assignee: []
created_date: '2026-12-22T02:02:00Z'
labels:
  - syntax
  - spec
  - convergence
  - edition-1
dependencies: []
references:
  - docs/design/adrs.org
  - docs/design/spec/01-notation.org
  - docs/design/spec/04-evaluation.org
  - docs/design/spec/05-callables.org
  - docs/design/spec/06-macros.org
  - docs/design/spec/07-control.org
  - docs/design/spec/09-objects-zos.org
  - docs/design/spec/10-modules.org
  - docs/design/spec/11-errors.org
  - docs/design/spec/13-ffi-embed.org
  - docs/book/syntax-reference.org
  - docs/book/language-reference.org
priority: high
type: task
ordinal: 260
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
在冻结 Edition 1 与发布 `v0.1.0` 前，彻底清零 `docs/design/adrs.org`、`docs/design/spec/*.org` 与 `docs/book/*.org` 之间的 P0 硬矛盾，确保每条语法与语义合同全仓唯一口径：

1. **宏卫生与展开错误归属**：对齐 `R-MACR-08`（自由引用归定义模块，符合 ADR-004 / R-MOD-13）与 `R-MACR-09`（展开期错误主 span 归调用点并保留展开链，符合 ADR-001 / R-ERR-02）。
2. **效应 `resume` 与 `Extent` 选项**：修正 `R-ERR-06`（`handler`/`handle` 子句 `resume` 绑定于局部函数槽而非值槽，符合 ADR-007 / R-CTRL-09）；统一 `Extent` `:cleanup` 关键字拼写（ADR-007 `:replay` vs `R-CTRL-08` `:each-exit` 二选一冻结）。
3. **空关键字、字符串转义与浮点打印往返**：修正 `R-NOTA-02`（与 `R-NOTA-09`/ADR-001 冲突，明确拒绝裸 `:`/`::` 以及空成员 `::alias/`）；修正 `language-reference.org` 过时表述（未知转义读取期拒绝；有限浮点 `1.0` 保类型打印）。
4. **`and`/`or` 命名空间口径**：对齐 ADR-002 与 `core.zio`，明确 `and`/`or` 为标准宏（不属于 18 特殊形式），移除 `R-CTRL-03` 的特殊形式表述与 `R-NOTA-21`/`language-reference.org` 中违反严格 Lisp-2 的 `#'and`/`#'or` 伪函数说法。
5. **ZOS 反射 `class-of` 自相矛盾**：修正 `R-ZOS-04`（明确 `class-of` 返回类对象或提供正式类对象获取入口，解决内置类型无法取得类对象传给 `class-precedence-list` 等反射原语的问题）。
6. **已清退拼写与错误分类表收口**：统一清理 `R-MOD-10`（`defpackage`）、`R-NOTA-17/21` 与 `syntax-reference.org`（`error!`/`signal-condition!`、62 特殊形式旧清单）；统一 `R-ERR-05`/`R-ERR-08`/`R-FFI-09` 的 `catch` 类别表数量与 `*error*` 退场状态；对齐 `R-MOD-09` vs `R-MOD-04`（脚本顶层 `require` 与 `load` 行为）；对齐 `R-CALL-01` 与 `language-reference.org` 对 `(#'f ...)` 复合调用头的合法性判定。
7. **Edition 1 稳定边界清理**：核查 `docs/design/spec/` 中所有标为 `Edition 1 必须` 的历史过渡行为，未收口项显式标为 `实验` 或移出 Edition 1 承诺，防止 `v0.1.0` 发布后被迫立刻开 Edition 2。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 逐项裁决并修复上述 12 处 ADR / spec / book 硬矛盾，确保 `adrs.org`、`spec/*.org` 与 `book/*.org` 口径 100% 一致
- [ ] #2 同步清理 `docs/book/syntax-reference.org` 与 `docs/book/language-reference.org` 中残留的已清退语法（`[params]`、`[x 1 y 2]` 永久别名、`error!`、`defpackage`、未知转义保留、`1.0` 打印为 `1`）
- [ ] #3 `docs/design/spec/` 内无「过渡兼容现状」冒充「稳定 Edition 1 合同」的条款
- [ ] #4 运行 `just test-org-syntax` 与链接/状态检查，确保手册示例与规范改动无回归
<!-- AC:END -->

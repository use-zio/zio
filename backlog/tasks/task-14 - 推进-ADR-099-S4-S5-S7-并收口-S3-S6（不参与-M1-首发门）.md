---
id: TASK-14
title: 推进 ADR-099 S4/S5/S7 并收口 S3/S6（不参与 M1 首发门）
status: To Do
assignee: []
created_date: '2026-12-15T08:35:44Z'
labels:
  - selfhost
  - adr099
dependencies: []
references:
  - docs/plan/current.md
  - docs/plan/tooling-selfhost.md
  - docs/design/adrs.org
priority: low
type: task
ordinal: 240
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
ADR-099 自举工作包中 S3/S6 部分、S4/S5/S7 尚未完成；这些工具链 Zio 化工作不参与 M1 首发判定，按阶段推进并保持替代等价验证。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 补齐 S4 MCP 协议层 harness seam 并记录等价验证
- [ ] #2 推进 S5 格式化/文档查询/JSON 与 S7 站点渲染归并
- [ ] #3 收口 S3/S6 缺口，不把 M1 未完成项混入自举替换
<!-- AC:END -->

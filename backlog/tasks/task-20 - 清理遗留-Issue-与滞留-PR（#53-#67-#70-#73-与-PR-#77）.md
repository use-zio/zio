---
id: TASK-20
title: 清理遗留 Issue 与滞留 PR（#53/#67/#70/#73 与 PR #77）
status: To Do
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - hygiene
  - issues
  - release
dependencies: []
references:
  - AGENTS.md
  - docs/plan/current.md
priority: high
type: task
ordinal: 200
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
在推进底盘瘦身与各个库演进前，先清理由历史验收沉淀下来的 8 个 Open Issues 与 1 个滞留 PR，把文档口径和已知边界封口：
- **PR #77**（`feat/agents-gate-policy`）：核对 `19debd1` 的 `AGENTS.md` 是否已包含「全量 Rust 门只在合并前执行」规则；若已吸纳则关闭 PR 并删除分支。
- **#67**（编译期错误逃逸 `try (catch any)`）：采纳方案 A，在 `language-reference.org` 写明编译期（宏展开/模块编译）错误不在运行期 handler 匹配范围，以文档补丁关闭。
- **#53**（VM 路径内联 `(module :export ...)` 导出失效）：按 ADR-098（唯一文件头模块声明）核验内联 `(module ...)` 是否已正式废弃；若已废弃直接关闭，否则补齐 VM loader 路径。
- **#70**（挂起任务收割不运行 `wind extent` 清理）与 **#73**（ZOS 等价方法歧义、类重定义迁移、槽协议五态）：在 Edition 1 / v0.1.0 文档中明确标注现状边界，同时为 #73 预留 `class-revision`/`instance-revision` 只读反射原语。
- 关联登记：#66 归入 TASK-21，#74 归入 TASK-24（随 `zioge` 上移 Zio 一次解决），#71/#75 归入 TASK-25 与 M2 库/发布阶段。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 PR #77 已核对完毕（合入或关闭）并清理 `feat/agents-gate-policy` 分支
- [ ] #2 #67 已通过 `language-reference.org` 文档补丁明确编译期例外口径并关闭
- [ ] #3 #53 已按 ADR-098 核验结论完成关闭或转入底盘修复
- [ ] #4 #70 与 #73 的 Edition 1 行为边界已在规范/发布文档中写清，无「规范承诺 vs 实际行为」预期差
<!-- AC:END -->

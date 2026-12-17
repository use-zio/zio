---
id: TASK-20
title: 清理遗留 Issue 与滞留 PR（#53/#67/#70/#73 与 PR #77）
status: Done
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - hygiene
  - issues
  - release
dependencies: []
references:
  - AGENTS.md
  - docs/design/spec/08-concurrency.org
  - docs/design/spec/09-objects-zos.org
  - docs/design/spec/10-modules.org
  - docs/design/spec/11-errors.org
priority: high
type: task
ordinal: 200
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
在推进底盘瘦身与各个库演进前，清理历史验收沉淀的遗留 Issue 与滞留 PR，核验并收口：
- **PR #77**（`feat/agents-gate-policy`）：基于 `0.0.1` 重置前旧版 `AGENTS.md`（`cacc75b`），已被 `e1aa461` 的 `just verify` 门禁体系与 `19debd1` 替代 → 已附说明关闭（待顺手删除远端旧分支）。
- **#53**（VM 路径内联 `(module :export ...)` 导出失效）：已由 `aeecdc5`（`FIX-MOD-1`）修复，并随 `77d6360`/`19debd1` 落地 ADR-098（唯一文件头模块声明、`docs/design/spec/10-modules.org`）移除旧内联形态 → 已关闭（`completed`）。
- **#67**（编译期错误逃逸 `try (catch any)`）：按方案 A 定案——`try`/`catch` 仅捕获运行期错误，宏展开与模块编译错误传播为装载错误（原文档已演进为 `docs/design/spec/11-errors.org`）→ 已关闭（`completed`）。
- **#70**（挂起任务收割与 `wind extent` 清理）：已由 `16022a1`（ADR-063/ADR-064，终止优先于清理、`termination_priority_contract.rs`）与 `3e3e5f7`（统一 VM `DynFrame`/`Extent` 生命周期）在 `docs/design/spec/08-concurrency.org` 裁决落地 → 已关闭（`completed`）。
- **#73**（ZOS 待裁决三项）：已由 `16022a1`/`b57e994`（ADR-068 事务化类重定义与惰性迁移、`R-ZOS-06`/`R-ZOS-07`、`update_class_contract.rs`/`slot_type_contract.rs`）在 `docs/design/spec/09-objects-zos.org` 裁决收口；剩余 M2 AMOP 与 `class-revision`/`instance-revision` 原语归入 `TASK-22` / `TASK-15` → 已关闭（`completed`）。
- 剩余 4 个活跃 Open Issues 均已归位：`#66` → `TASK-21`、`#74` → `TASK-24`、`#71` → `TASK-25`、`#75` → M2 发行目录层。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 PR #77 已核对关闭（已被 `e1aa461` `just verify` 门禁体系替代，待集中清理远端旧分支）
- [x] #2 #67 已按方案 A 定案（编译期例外口径对应 `docs/design/spec/11-errors.org`）并关闭
- [x] #3 #53 已核验 `aeecdc5`/`77d6360`/`19debd1`（ADR-098 文件头模块切换）并关闭
- [x] #4 #70（ADR-063/064）与 #73（ADR-068）已核验规范与合同落地并关闭，剩余原语需求已转入 `TASK-22`
<!-- AC:END -->

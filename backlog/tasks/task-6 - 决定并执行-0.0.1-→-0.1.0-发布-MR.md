---
id: TASK-6
title: 决定并执行 0.0.1 → 0.1.0 发布 MR
status: To Do
assignee: []
created_date: '2026-12-15T08:35:16Z'
labels:
  - release
  - decision
  - blocked
dependencies:
  - TASK-1
  - TASK-3
  - TASK-5
references:
  - docs/plan/release.md
  - AGENTS.md
priority: high
type: task
ordinal: 60
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
普通 MR 不得改版本；是否升到 0.1.0 必须评审，若批准只在专用 release MR 使用 tools/bump-version.sh 同步版本，并说明 zioge 兼容影响。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 用户明确批准版本决定与发布时机
- [ ] #2 只在专用 release MR 执行 tools/bump-version.sh，更新 CHANGELOG 并重建 WASM
- [ ] #3 完成 just version-check、just verify release 与匹配 tag，记录 zioge 兼容影响
<!-- AC:END -->

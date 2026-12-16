---
id: TASK-1
title: 冻结候选修订并取得提交批准
status: To Do
assignee: []
created_date: '2026-12-15T08:34:45Z'
labels:
  - release
  - blocked
dependencies: []
references:
  - docs/plan/current.md
  - AGENTS.md
priority: high
type: task
ordinal: 10
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
当前工作树包含本轮全部实现和文档改动但未提交；在得到用户明确批准前不得 commit/push/tag。先整理差异、确认已有验证证据和 dirty tree，再形成可复现候选修订。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 当前工作树差异已整理清楚，不覆盖用户或其他代理的无关修改
- [ ] #2 获得用户明确批准后才创建候选提交；未批准前保持未提交状态
- [ ] #3 候选修订号、日期与验证入口记录在 docs/plan/current.md
<!-- AC:END -->

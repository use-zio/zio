---
id: TASK-2
title: 候选修订复跑自举固定点与生产入口
status: To Do
assignee: []
created_date: '2026-12-15T08:35:15Z'
labels:
  - release
  - selfhost
dependencies:
  - TASK-1
references:
  - docs/plan/current.md
  - justfile
priority: high
type: task
ordinal: 20
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
候选修订冻结后必须重新验证编译后程序行为、三阶段自举固定点与生产入口不回退 Stage 0；2026-12-14 的旧结果不能复用。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 候选修订运行 just test-self-host-raw 或 just verify selfhost，并记录修订、日期、环境、退出码
- [ ] #2 编译后程序行为与三阶段固定点通过
- [ ] #3 确认生产入口不回退 Stage 0，并核对引导子集与反射机制收缩
<!-- AC:END -->

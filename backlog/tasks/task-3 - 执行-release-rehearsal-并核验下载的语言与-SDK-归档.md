---
id: TASK-3
title: 执行 release rehearsal 并核验下载的语言与 SDK 归档
status: To Do
assignee: []
created_date: '2026-12-15T08:35:15Z'
labels:
  - release
  - external
dependencies:
  - TASK-1
references:
  - docs/plan/current.md
  - docs/plan/release.md
priority: high
type: task
ordinal: 30
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
以候选修订执行发布演练，下载实际发布的 zio 与 zio-c-embed 归档，核对摘要、release-info.json 和构建身份，不能只验证本地装配树。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 候选修订完成 release rehearsal 并产出可下载的 zio 与 zio-c-embed 归档
- [ ] #2 核对 sha256sums.txt、release-info.json 与 ADR-049 构建身份
- [ ] #3 记录下载路径、摘要、目标与未测范围
<!-- AC:END -->

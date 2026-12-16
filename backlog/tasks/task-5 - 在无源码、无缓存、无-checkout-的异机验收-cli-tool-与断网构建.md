---
id: TASK-5
title: 在无源码、无缓存、无 checkout 的异机验收 cli-tool 与断网构建
status: To Do
assignee: []
created_date: '2026-12-15T08:35:16Z'
labels:
  - release
  - external
dependencies:
  - TASK-3
references:
  - docs/plan/current.md
  - docs/plan/roadmap.md
priority: high
type: task
ordinal: 50
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
使用下载归档在另一台机器验证干净安装、依赖锁定、断网冻结安装、文件处理和授权子进程；本机容器隔离不算异机。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 机器没有源码 checkout、原缓存和原仓库访问
- [ ] #2 完成 cli-tool、断网冻结安装与离线构建验收并记录锁字节对比
- [ ] #3 记录两个 runner、目标、摘要和 R7 证据
<!-- AC:END -->

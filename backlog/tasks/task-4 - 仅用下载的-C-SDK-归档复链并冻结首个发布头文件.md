---
id: TASK-4
title: 仅用下载的 C SDK 归档复链并冻结首个发布头文件
status: To Do
assignee: []
created_date: '2026-12-15T08:35:15Z'
labels:
  - release
  - sdk
  - external
dependencies:
  - TASK-3
references:
  - docs/plan/current.md
  - docs/plan/release.md
priority: high
type: task
ordinal: 40
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
外部 C 工程只能使用从归档下载的 include、lib 和示例完成编译链接调用，验证 ABI、错误传播、资源释放、句柄生命周期与默认零授权。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 下载归档中的头、库、示例可独立编译链接并调用 Zio 制品
- [ ] #2 验证 ABI 拒绝、错误传播、释放、句柄生命周期与默认零授权
- [ ] #3 冻结首个发布头文件（A4）并记录结果
<!-- AC:END -->

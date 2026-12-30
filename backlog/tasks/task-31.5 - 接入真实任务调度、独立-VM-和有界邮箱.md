---
id: TASK-31.5
title: 接入真实任务调度、独立 VM 和有界邮箱
status: To Do
assignee: []
created_date: '2026-12-27T11:23:03Z'
labels:
  - tasks
  - effects
dependencies: []
references:
  - libs/std/src/tasks.zio
  - langs/core/tests/effects_tasks_contract.rs
  - docs/design/spec/08-concurrency.org
parent_task_id: TASK-31
priority: high
type: bug
ordinal: 315
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
评审 P0-1、10、13。替换 tasks--exec-isolated-spec 的 :add、:echo、:wait 特判，去掉以 pending 抛错模拟等待的路径。邮箱只移动 head 会长期持有已消费消息。终态回调可重入。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 由真实调度器运行同 VM 任务与独立 VM。用可传输的普通任务验证独立堆、根处理器、授权衰减与父子状态隔离。拒绝父闭包、同步 chan 和活跃句柄跨界。目标不支持时显式拒绝。
- [ ] #2 容量 1 的邮箱反复收发后保有引用和空间仍有界。覆盖满时背压、空时挂起、超时、关闭唤醒、排空和合法 nil，不改变同步通道合同。
- [ ] #3 先取得唯一终态权再执行用户清理。清理回调中重入完成或再次取消、成功与取消交错时只交付一次。await 等待实际收割，作用域退出不遗留子任务，清理钩子不得挂起。
<!-- AC:END -->

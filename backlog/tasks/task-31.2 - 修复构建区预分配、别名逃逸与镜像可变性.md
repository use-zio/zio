---
id: TASK-31.2
title: 修复构建区预分配、别名逃逸与镜像可变性
status: To Do
assignee: []
created_date: '2026-12-27T11:23:03Z'
labels:
  - buffer
  - image
dependencies: []
references:
  - langs/core/src/value.rs
  - langs/core/src/builtins/buffer.rs
  - langs/core/assets/std/core.zio
  - langs/core/src/image/mod.rs
  - langs/core/src/image/restore.rs
  - langs/core/tests/byte_operations_contract.rs
parent_task_id: TASK-31
priority: high
type: bug
ordinal: 312
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
评审 P0-4 至 P0-6。encode-value 把 16 MiB 默认预算传成初始容量，ByteBuilderCell::new 直接预留。with-buffer 的清理引用可被 set! 改写的用户变量。Bytes 以 buffer 节点保存，恢复为可写 Buffer。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 独立区分初始容量与最大预算。编码 -1 仅输出 03 01，不预留整个默认预算。测分配请求和峰值。极大容量、算术溢出和分配失败在修改前返回受控错误。
- [ ] #2 保存 out 别名后执行 (set! out nil)，正常、异常、取消和非局部退出均由卫生的内部所有者只发布或清理一次。逃逸写别名、派生视图和迟到恢复均不能使用已撤销资源。检查 with-tasks、with-foreign-session 同类路径。
- [ ] #3 覆盖原任务 AC2、AC3 的窗口、复制、冻结、失败原子性与回填。更新 Prelude 源后按仓库流程重建并核对制品。
- [ ] #4 给不可变字节独立的镜像表示。真实保存和恢复后核对类型、内容、相等性、哈希与拒绝写入，既有可变 Buffer 仍可写。
<!-- AC:END -->

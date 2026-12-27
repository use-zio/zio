---
id: TASK-31.7
title: 实现共享映射、只读访问和租约收割
status: To Do
assignee: []
created_date: '2026-12-27T11:23:03Z'
labels:
  - ffi
  - memory
dependencies:
  - TASK-31.2
  - TASK-31.6
references:
  - libs/std/src/foreign.zio
  - langs/core/src/builtins/buffer.rs
  - langs/core/tests/ffi_process_zbw2_contract.rs
parent_task_id: TASK-31
priority: high
type: bug
ordinal: 317
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
评审 P0-3。map-memory 当前复制 backing 到新 Builder，region-bytes 还可能暴露可写对象。把实际映射、权限和物理借用计数放在可信机制中。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 原提供者合法写入后映射能看到更新，显式副本不变。只读窗口及全部派生别名拒绝改写，不能通过取底层 Builder 绕过检查。
- [ ] #2 核对真实映射范围、局部偏移、对齐、溢出、布局与同步。窗口关闭立即吊销逻辑访问，设备或进程仍在访问时禁止回收。
- [ ] #3 跨进程只传可重建的区域和租约身份。测试代际复用、双重关闭、迟到释放、取消后设备完成。Arrow 多缓冲和张量设备内存按可用能力分别验证，不兼容时拒绝或按显式约定复制。
<!-- AC:END -->

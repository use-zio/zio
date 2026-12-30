---
id: TASK-31.4
title: 修复流回退递归与写端终态
status: To Do
assignee: []
created_date: '2026-12-27T11:23:03Z'
labels:
  - io
  - effects
dependencies: []
references:
  - libs/std/src/io.zio
  - libs/std/src/http.zio
  - langs/core/tests/effects_tasks_contract.rs
parent_task_id: TASK-31
priority: high
type: bug
ordinal: 314
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
评审 11–12。IOStream 的 write-chunk 与 write-all 默认方法可互调。对照 HTTPBody 和自定义只读流。finish 仅刷新和设置状态时，多个具体写入口仍能继续写。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 只读流上非空写入立即报告不支持，默认方法无循环。仅实现一项写协议的流有确定的适配行为。
- [ ] #2 短写按已确认字节推进，验证空写、零进度、部分失败、撤销和进度未知。不能重复提交。读入目标的权限和范围受处理器约束。
- [ ] #3 覆盖 MemoryStream、BufferedStream、UTF8Stream、TCPSocket 和 FileStream。finish 等待真实写端确认并可被处理器观察，成功后所有写入口拒绝续写，失败仍只清理一次。区分 flush、finish、close，双工读端保持独立。
<!-- AC:END -->

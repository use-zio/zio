---
id: TASK-31.6
title: 让外语声明和调用受真实宿主授权约束
status: To Do
assignee: []
created_date: '2026-12-27T11:23:03Z'
labels:
  - ffi
  - capabilities
dependencies:
  - TASK-31.1
references:
  - libs/std/src/foreign.zio
  - toolchain/cli/src/foreign_require.rs
  - langs/core/tests/ffi_process_zbw2_contract.rs
  - docs/design/ffi.org
parent_task_id: TASK-31
priority: high
type: bug
ordinal: 316
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
评审 P0-2。当前 make-grant 可以从普通集合生成模拟权限，摘要只要求非空，foreign-call 未绑定真实注册表。模拟处理器仍可保留，但不能给真实 Provider 提供授权。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 启动器持有真实能力上限，校验 FFI_MANIFEST 的锁定制品摘要、接口、后端、目标、签名、调用约定及所有权。错误摘要、缺节和目标不符在激活前拒绝。
- [ ] #2 通过真实 Provider 拒绝普通对象伪造的 :unsafe-native、错会话、错代际、未登记导出和调用前撤权。失败路径真实提交数为零，可选缺权保留函数名。
- [ ] #3 普通 require、函数槽和经 call 调用的函数值使用同一绑定，遵守 ForeignEffect、接收者身份、回调与续体屏障。分别记录四类后端可用性及平台裁剪，禁止静默降级。
<!-- AC:END -->

---
id: TASK-31.8
title: 打通锁定 Python 环境和生产 ZBW2 会话
status: In Progress
assignee: []
created_date: '2026-12-27T11:23:03Z'
labels:
  - ffi
  - python
  - zbw2
dependencies:
  - TASK-31.3
  - TASK-31.6
  - TASK-31.7
references:
  - toolchain/cli/src/foreign_require.rs
  - contribs/native/py/src/sidecar.rs
  - langs/core/tests/ffi_process_zbw2_contract.rs
  - docs/design/binary-wire-v2.org
parent_task_id: TASK-31
priority: high
type: bug
ordinal: 318
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
现有 Rust 测试直接启动内嵌 python3 脚本，生产 sidecar 仍为 NDJSON。保留有用的格式单测，新增从应用到真实受监管 Worker 的端到端证据。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 实际 Zio 程序经 #!py 导入、函数槽、ForeignEffect、受信 Provider 和生产 ZBW2 管道调用锁定 Python 环境，验证制品与环境摘要。至少覆盖标量、pandas 远端对象与批量共享数据。
- [x] #2 按协商合同处理 HELLO/ACK、新会话身份、帧与在途上限、CALL_REQ 的目标/方法/参数/关键字映射、带会话及代际的句柄释放和带租约的映射释放。校验方向与载荷形状。
- [x] #3 验证逐字节拆帧、粘包、截断、背压、乱序响应、取消竞态、崩溃重启、过期句柄与迟到释放。非幂等调用不自动重放，检查子进程、句柄和租约残留。
<!-- AC:END -->

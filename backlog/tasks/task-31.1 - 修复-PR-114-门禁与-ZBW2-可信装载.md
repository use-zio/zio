---
id: TASK-31.1
title: 修复 PR 114 门禁与 ZBW2 可信装载
status: In Progress
assignee: []
created_date: '2026-12-27T11:23:02Z'
labels:
  - loader
  - ci
dependencies: []
references:
  - langs/core/src/vm/loader.rs
  - langs/core/src/vm/wire_zbw2/mod.rs
  - langs/zbw/src/container.rs
  - langs/core/src/image/zbw2.rs
  - https://github.com/use-zio/zio/actions/runs/51934634244/job/160571285104
parent_task_id: TASK-31
priority: high
type: bug
ordinal: 311
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
上游 98815ea 的 Fast gate 在 loader.rs:658 因文档注释后空行失败，后续 Rust 检查被跳过。ContainerView 识别段号后，真实模块消费者还要验证载荷类型、ABI 和所有关键节。对比 vm/wire.rs:619 的原有上限以及 image/zbw2.rs:413 的节点和元素预算。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 修复 Clippy 根因，不降低检查等级。重新执行 Fast gate 和曾跳过的 Rust、LSP 与扩展合同。独立排查 MR Preview 启动失败并记录结果。
- [x] #2 通过真实装载入口拒绝错误 ABI、错载荷、未知或未实现的关键节，包括不适用的 FFI_MANIFEST、EXEC_WORDS、INTERFACE_TABLE、HEAP_GRAPH、BUNDLE_INDEX。合法辅助节仍可跳过。
- [x] #3 在分配前校验函数数、单函数指令数及总预算，嵌套模块和共享池引用计入累计消耗。用边界值与超一项输入对照 ZBW1，放宽限制须给出依据。
- [x] #4 镜像节点数与单集合长度分开设限，低节点数下含超过 65536 个字节的合法 Buffer 可在字节预算内往返，超预算返回可诊断错误。
<!-- AC:END -->

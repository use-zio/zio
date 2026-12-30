---
id: TASK-31.3
title: 打通真实模块的 ZBW2 互读、裁剪与编译固定点
status: To Do
assignee: []
created_date: '2026-12-27T11:23:03Z'
labels:
  - zbw2
  - self-hosting
dependencies:
  - TASK-31.1
  - TASK-31.2
references:
  - libs/std/src/zbw2.zio
  - langs/core/src/vm/wire_zbw2/value.rs
  - langs/core/tests/zbw2_bootstrap_contract.rs
  - docs/design/binary-wire-v2.org
parent_task_id: TASK-31
priority: high
type: bug
ordinal: 313
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
评审 7–9。现有测试的手工容器缺 MODULE_META、PROTO_TABLE 和 BYTECODE，仅通过 ContainerView。检查 Zio 写侧与 Rust 读取端在常量 DAG、点对尾值和集合顺序上的差异。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 对 List、Vector、Map、Set 验证常量池 DAG 回引和 Frame 内联模式。合法共享子图往返，拒绝自引、前向引用、截断、非最短整数和嵌套活动资源。
- [ ] #2 点对 (a . b) 及多头点表的尾值完整往返。相同 Map 或 Set 以不同插入顺序生成相同字节。两端拒绝乱序、重复键和重复成员。
- [ ] #3 真实源码经过编译、纯 Zio 写出、ModuleArtifact::from_wire_zbw2 加载和执行，再编译与编码，核对结果与确定性字节。保留独立黄金向量及坏 CRC、目录、引用和预算拒绝例。
- [ ] #4 裁剪后重算偏移和校验，真实装载结果不变。按保留字节数测复制量和耗时，纠正整体 O(1) 的不实描述。完成固定点前保留可用 Stage-0。
<!-- AC:END -->

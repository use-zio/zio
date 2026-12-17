---
id: TASK-23
title: vm/wire 切换无依赖紧凑二进制格式并移除 zio-core 的 serde_json
status: To Do
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - core
  - perf
  - slimming
dependencies:
  - TASK-22
references:
  - langs/core/src/vm/wire.rs
  - langs/core/src/builtins/json.rs
  - langs/core/src/prelude_artifact.rs
priority: high
type: task
ordinal: 230
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
打破引导闭环，优先将 `langs/core/src/vm/wire.rs`（66 KB）与内嵌 prelude（`core.wire.json`，约 923 KB）从 `serde_json` 文本反序列化切换为无外部依赖的紧凑二进制格式：
- 消除启动期 `+4.2 ms` 冷启动残余开销并显著缩短三阶段自举固定点（`test-self-host-raw`）耗时；
- 彻底移除 `zio-core` 对 `serde_json` 的依赖；
- 将用户态 JSON 编解码从 `langs/core/src/builtins/json.rs` 迁移为纯 Zio 实现（`libs/zio/json.zio`），受 fuel 与续体控制且全平台零 FFI 装箱开销。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 `vm/wire.rs` 与 `.zioc`/prelude 切换为无外部依赖的紧凑二进制格式，Native/WASM/ESP32 一致加载
- [ ] #2 `langs/core/Cargo.toml` 移除 `serde_json` 依赖，冷启动延迟较基线显著下降并记录实测数据
- [ ] #3 JSON 编解码迁入纯 Zio 实现并通过既有 JSON 行为合同测试
<!-- AC:END -->

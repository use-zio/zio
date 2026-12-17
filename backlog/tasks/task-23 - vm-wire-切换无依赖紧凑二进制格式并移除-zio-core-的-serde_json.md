---
id: TASK-23
title: 第二阶段同步线：激进性能优化（VM 热路径优化 + ZBW1 二进制 Wire 拔掉 serde_json）
status: In Progress
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - core
  - perf
  - vm
  - slimming
dependencies:
  - TASK-22
references:
  - docs/design/core-boundary.org
  - docs/design/binary-wire-v1.org
  - docs/plan/vm-engine-split-and-perf.md
  - langs/core/src/value.rs
  - langs/core/src/vm/engine.rs
  - langs/core/src/vm/wire.rs
  - langs/core/src/prelude_artifact.rs
  - langs/core/benches/zio_bench.rs
priority: high
type: task
ordinal: 220
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
在 `TASK-22` 冻结边界后，与 `TASK-24`（核心重构与模块迁出）**同步推进**，在保证内核架构干净的前提下执行激进性能优化（详细路线见 `docs/plan/vm-engine-split-and-perf.md` 与 `docs/design/binary-wire-v1.org`）：

### A. VM 运行时热路径激进优化（配合 `vm/engine.rs` 拆分）
1. **紧凑值表示（Compact Value → 16B 门禁 / 64-bit NaN-boxing 评估）**：压缩 `value.rs` 中 `Value` 尺寸，降低操作数栈与堆缓存未命中，同时保持精确 GC 根集追踪安全无 UB。
2. **扁平紧凑字节码与专用快路径操作码**：消除 `Instruction` 内嵌堆对象，在拆分后的 `dispatch`/`ops` 中为高频整数算术/比较、固定参数调用、局部槽读写引入专用快路径。
3. **单态内联缓存（Inline Cache）**：为全局槽位查找与 ZOS 泛化函数分派（复用 `gf_dispatch_epoch` 失效）引入轻量 IC。
4. **零分配热路径**：优化无状态 `handle`、`TailCall` 与短生命周期帧分配，减少热循环堆分配。

### B. 装载链与冷启动优化（`ZBW1` 规范见 `docs/design/binary-wire-v1.org`）
1. **Stage 1**：`vm/wire.rs`、`prelude_artifact.rs`、`vm/loader.rs`（段级 `strip_wire_docs`）、`vm/frontend.rs`、`bundle.rs` 切换无外部依赖的 `ZBW1` 紧凑二进制格式，打掉 `+4.2 ms` 冷启动残余并大幅压缩三阶段自举固定点耗时。
2. **Stage 2 & 3（联动 `TASK-24`）**：清空 `io.rs`/`builtins/io.rs`/`wasm.rs` 的零星 `serde_json` 使用、迁出纯 Zio JSON、`image/*` 堆图切 `ZBW1`，最终从 `langs/core/Cargo.toml` 彻底移除 `serde_json`。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 完成 `langs/core/src/` 全部 14 处 `serde_json` 落点盘点并归档 `docs/design/binary-wire-v1.org`（ZBW1 规范）与 `docs/plan/vm-engine-split-and-perf.md`
- [ ] #2 VM 热路径优化（`Value` 16B/NaN-boxing、扁平紧凑字节码与快路径操作码、单态内联缓存、零分配帧/效应路径）在 `zio_bench.rs` 中取得显著基准提升并记录前后对比
- [ ] #3 `vm/wire.rs` 与 `core.wire.bin` 切换 `ZBW1`，Native/WASM/ESP32 逐字节一致加载，冷启动与自举耗时显著下降
- [ ] #4 联动 `TASK-24` 完成剩余调用点清理，`langs/core/Cargo.toml` 彻底移除 `serde_json`
<!-- AC:END -->

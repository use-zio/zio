---
id: TASK-23
title: vm/wire 切换无依赖紧凑二进制格式并移除 zio-core 的 serde_json
status: In Progress
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - core
  - perf
  - slimming
dependencies:
  - TASK-22
references:
  - docs/design/binary-wire-v1.org
  - langs/core/src/vm/wire.rs
  - langs/core/src/vm/loader.rs
  - langs/core/src/vm/frontend.rs
  - langs/core/src/prelude_artifact.rs
  - langs/core/src/bundle.rs
  - langs/core/src/builtins/json.rs
priority: high
type: task
ordinal: 230
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
打破引导闭环，将 `langs/core/src/vm/wire.rs` 与内嵌 prelude（`core.wire.json`，约 923 KB）切换为无外部依赖的紧凑二进制格式 **ZBW1**（完整规范与 14 个 `serde_json` 落点盘点见 `docs/design/binary-wire-v1.org`）：

- **Stage 1（启动链与冷启动收益）**：实现 `ZBW1` 编解码器，`vm/wire.rs`、`prelude_artifact.rs`、`vm/loader.rs`（段级 `strip_wire_docs`）、`vm/frontend.rs`、`bundle.rs` 切换为 `ZBW1`，消除 `+4.2 ms` 冷启动残余并提速三阶段自举固定点。
- **Stage 2（零星耦合与纯 Zio JSON）**：清理 `io.rs`（强类型 `ProcSpawnConfig`）、`builtins/io.rs`（字符串转义）、`wasm.rs`（直构造 `JsValue`），并将 `builtins/json.rs` 迁移为纯 Zio 实现（`libs/zio/json.zio`）。
- **Stage 3（联动 TASK-24 彻底拔掉 `serde_json`）**：将 `image/*`（4 文件）与 `doc.rs::from_payload` 切至 `ZBW1` 堆图原语，随后从 `langs/core/Cargo.toml` 移除 `serde_json`。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 完成全仓 `langs/core/src/` 全部 14 处 `serde_json` 落点盘点，并起草 `docs/design/binary-wire-v1.org`（ZBW1 规范与三阶段迁移计划）
- [ ] #2 Stage 1：`vm/wire.rs`、`prelude_artifact.rs`、`vm/loader.rs`、`bundle.rs` 切换 `ZBW1`，Native/WASM/ESP32 逐字节一致加载并记录冷启动实测对比
- [ ] #3 Stage 2：清理 `io.rs`/`builtins/io.rs`/`wasm.rs` 的 `serde_json` 使用，JSON 编解码迁入纯 Zio（`libs/zio/json.zio`）并通过既有合同
- [ ] #4 Stage 3（联动 TASK-24）：`image/*` 与 `doc.rs` 切至 `ZBW1` 堆图原语，`langs/core/Cargo.toml` 彻底移除 `serde_json`
<!-- AC:END -->

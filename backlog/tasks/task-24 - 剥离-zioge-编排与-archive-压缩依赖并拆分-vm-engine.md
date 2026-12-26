---
id: TASK-24
title: 第二阶段主线：重构核心代码（拆 vm/engine、隔离 AST、收敛测试）并分批迁出 Zio 承载模块
status: In Progress
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - core
  - refactor
  - slimming
  - zioge
  - ffi
dependencies:
  - TASK-22
references:
  - docs/design/core-boundary.org
  - docs/plan/vm-engine-split-and-perf.md
  - langs/core/src/vm/engine.rs
  - langs/core/src/interpreter.rs
  - langs/core/src/eval.rs
  - langs/core/src/image/zioge.rs
  - langs/core/src/archive.rs
  - langs/core/src/archive_tar.rs
  - langs/core/Cargo.toml
priority: high
type: task
ordinal: 215
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
在 `TASK-22` 边界冻结后，与 `TASK-23`（激进性能优化）及 `TASK-8`（62→18 特殊形式）**同步推进**核心重构与 Zio 模块迁出（第一刀执行蓝图已落盘 `docs/plan/vm-engine-split-and-perf.md`）：

### A. 核心代码重构与构建瘦身
1. **拆分 `vm/engine.rs`（478 KB）**：按 `docs/plan/vm-engine-split-and-perf.md` 拆分为 `mod`/`dispatch`/`ops`/`calls`/`effects`/`extent`/`gc_roots` 7 个子模块（单文件 ≤ 2,000 行），纯机械拆分零行为回归。
2. **隔离 Stage-0 AST 求值面**：将 `interpreter.rs`（111 KB）与 `eval.rs`（93 KB）收口到 Cargo feature `stage0-ref`（或 `#[cfg(test)]`），默认 Native / WASM / ESP32 release 产物不再编译链接。
3. **收敛测试目标**：将 `langs/core/Cargo.toml` 中 11 个常规独立 `[[test]]` 并入 `contracts` 单二进制。
4. **补齐内核最小原语**：ZOS 补 `class-revision` / `instance-revision` 只读反射；`io.rs` 的 `ProcRequest::Spawn` 改强类型 `ProcSpawnConfig`。

### B. 分三批把 Zio 应承担的模块迁出 `zio-core`
- **Batch 1（最先动）**：剥离 `archive.rs`/`archive_tar.rs`（拔掉 `zip`/`tar`/`flate2`，在 `libs/zio/` 定义统一压缩 Effect/Protocol 对接平台 Provider）；`image/*`（174 KB）编排与清单校验上移 Zio（顺手闭环 #74 `:features`/`:target`/provenance），Rust 仅留 `heap-snapshot`/`heap-restore` 原语。
- **Batch 2**：`fmt.rs`（43 KB）迁入 `toolchain/fmt.zio`；`builtins/query*.rs` + `doc.rs`（79 KB）渲染逻辑迁入 `toolchain/query.zio`；`builtins/json.rs`（11.5 KB）迁入纯 Zio `libs/zio/json.zio`；高阶集合/字符串工具从 `builtins/{collections,strings}.rs` 迁入 `libs/zio/`。
- **Batch 3**：`bundle.rs` + `experiment.rs` + `harness.rs` + `builtins/package.rs`（141 KB）编排逻辑迁入 `toolchain/`。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 输出 `docs/plan/vm-engine-split-and-perf.md` 拆分与性能优化蓝图
- [x] #2 `vm/engine.rs` 拆分为职责清晰的子模块（9 个文件，单文件 ≤ 1,588 行），常规合同测试已并入 `contracts` 单二进制
- [ ] #3 `interpreter.rs` / `eval.rs` 经 `stage0-ref` 隔离出默认 release 构建，ZOS 补齐修订反射原语
- [ ] #4 Batch 1 完成：`zio-core` 移除 `zip`/`tar`/`flate2` 强依赖；`zioge` 编排与校验上移 Zio 并关闭 #74
- [ ] #5 Batch 2/3 完成：`fmt`、`query`、`json`、高阶集合及 `bundle`/`experiment`/`harness` 迁出 `zio-core`，`just verify` 全绿
<!-- AC:END -->

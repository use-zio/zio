---
id: TASK-22
title: 梳理并冻结 zio-core 三层边界（Rust 最小内核 vs Zio 自举 vs FFI）
status: Done
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - architecture
  - core
  - self-hosting
dependencies:
  - TASK-20
references:
  - docs/design/core-boundary.org
  - docs/design/binary-wire-v1.org
  - docs/design/repository-structure.org
  - docs/plan/special-forms-migration.md
  - langs/core/src/lib.rs
priority: high
type: task
ordinal: 205
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
已完成 `zio-core` 三层边界与 4 个灰色地带（基础内建切分、Stage-0 AST 隔离退场、分三批迁出高层工具链与容器模块、干净且激进的性能优化方向）的最终拍板，并冻结写入 `docs/design/core-boundary.org`（`#+STATUS: Frozen (TASK-22)`）。

冻结后的三阶段总推进顺序已同步至 `TASK-23`、`TASK-24`、`TASK-25`：
1. 第一阶段（已完成）：`TASK-20`（遗留清账）+ `TASK-21`（#66 核销）+ `TASK-22`（边界冻结）。
2. 第二阶段（同步推进）：`TASK-24`（核心重构 + 分批迁出 Zio 承载模块）× `TASK-23`（ZBW1 二进制 Wire + VM 热路径激进性能优化）× `TASK-8`（62→18 特殊形式宏化）。
3. 第三阶段：`TASK-25`（`libs/` 与 `toolchain/` 边界收口 + 各个库全面演进）。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 冻结 `docs/design/core-boundary.org` 三层边界规范，逐模块明确「留 Rust / 迁 Zio / 走 FFI」归属
- [x] #2 明确每个上移模块在 Rust 内核侧所需保留的最小原语清单（含 `numeric`/`collections`/`strings` 切分、ZOS 修订反射原语、`stage0-ref` 隔离策略）
- [x] #3 确立「先边界冻结 → 核心重构/激进性能优化/迁出 Zio 同步推进 → 各个库建设」的新优先级并同步至 `TASK-23..25`
<!-- AC:END -->

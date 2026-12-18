---
id: TASK-25
title: 第三阶段：理顺 libs 与 toolchain 分层边界并系统推进各个库演进
status: In Progress
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - architecture
  - libs
  - toolchain
dependencies:
  - TASK-22
  - TASK-23
  - TASK-24
references:
  - docs/design/core-boundary.org
  - docs/design/repository-structure.org
  - libs/zio/io.zio
  - libs/zio/http.zio
  - libs/zio/json.zio
  - libs/zio/archive.zio
  - libs/pkg/manifest.zio
  - langs/core/tests/pure_zio_libs_contract.rs
priority: medium
type: task
ordinal: 250
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
在第二阶段（`TASK-24` 核心重构与模块迁出 + `TASK-23` 激进性能优化）把 `zio-core` 底盘做干净、做快之后，进入第三阶段全面建设各个库：

1. **工具链代码迁出 `libs/` → `toolchain/`**：将 `libs/pkg/manifest.zio`、`libs/plugins/` 以及第二阶段自举迁出的 `fmt`、`zioge`（已于 Cut 21 剥离至独立 crate `langs/zioge`）、`bundle`、`query` 统一归口 `toolchain/`，消除构建期改写模块头的 hack。
2. **确立四个清晰的库层级**：
   - **`libs/zio/`（核心运行时电池）**：在 `io.zio`/`http.zio`/`proc.zio`/`shape/` 基础上，承接纯 Zio `json.zio`（RFC 8259 + `$keyword`/`$symbol`/`$rational` 标签协议）、高阶集合/字符串组合、统一压缩 Effect 协议 `archive.zio`（ADR-045 路径校验 + `ArchiveEffect`）以及 #71（HTTP 增量流式 body 迭代宿主能力）。
   - **`libs/std/`（纯 Zio 通用抽象）**：`datalog.zio`、`entity.zio`、`persistent.zio`、`pipeline.zio` 保持零宿主依赖、全平台通吃；后续按 ADR-100/102 拆分为 `collections`/`iter` 与独立生态扩展。
   - **`libs/numa/` & `libs/rill/`（官方领域包）**：`numa`（数值/向量/张量，重算子对接 `contribs/tensor` 或 FFI Provider）、`rill`（CLI/应用框架，首个带 `package.zio` 的官方包）独立演进。
   - **`libs/interop/`（外语互操作封装）**：在 `js.zio` 基础上统一承接 Python/C 互操作辅助库。
3. **同步收口目录卫生**：根目录 `DESIGN.md` → `apps/site/`、`Dockerfile.zio` → `contribs/packaging/docker/`、`docs/plan/current.md` 归档，以及 M2 规划 #75（发行记录与制品目录层）。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 `libs/pkg`、`libs/plugins` 与自举工具链代码统一归位 `toolchain/`，开发态与安装态模块身份一致（已完成：`zio-zioge` 独立 crate 剥离；待完成：目录迁入 `toolchain/` 及 ADR-101/102 切换）
- [x] #2 `libs/zio`、`libs/std`、`libs/numa`、`libs/rill`、`libs/interop`、`libs/pkg`、`libs/plugins` 与工具链 crates 的职责与依赖边界同步写入 `docs/design/repository-structure.org`
- [ ] #3 `libs/zio` 承接纯 Zio `json`、高阶集合与压缩 Effect 协议，并落地 #71 流式 HTTP body 迭代接口（已完成：`zio/json` 与 `zio/archive` 纯 Zio 端到端契约测试与 Rust `builtins/json` 一致性验证；待完成：高阶集合与 #71 流式 HTTP body）
<!-- AC:END -->

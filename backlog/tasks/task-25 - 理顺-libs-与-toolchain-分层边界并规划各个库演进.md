---
id: TASK-25
title: 理顺 libs 与 toolchain 分层边界并规划各个库演进
status: To Do
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - architecture
  - libs
  - toolchain
dependencies:
  - TASK-22
  - TASK-24
references:
  - docs/design/repository-structure.org
  - libs/zio/io.zio
  - libs/zio/http.zio
  - libs/pkg/manifest.zio
priority: medium
type: task
ordinal: 250
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
在 `zio-core` 底盘做干净、内核边界稳定之后，先理顺 `libs/` 与工具链的目录和模块身份边界，再系统推进各个库的建设：
1. **工具链代码迁出 `libs/` → `toolchain/`**：将 `libs/pkg/manifest.zio`、`libs/plugins/` 以及后续自举出来的 `fmt`、`zioge` 编排、`bundle`、`query` 统一迁入 `toolchain/`，消除打包脚本在构建期改写模块头的 hack。
2. **确立四个清晰的库层级**：
   - **`libs/zio/`（核心运行时电池）**：在现有 `io.zio`/`http.zio`/`proc.zio`/`shape/` 基础上，承接 `json.zio`、基础集合高阶操作、统一压缩 Effect 协议以及 #71（HTTP 增量流式 body 迭代宿主能力）。
   - **`libs/std/`（纯 Zio 通用抽象）**：`datalog.zio`、`entity.zio`、`persistent.zio`、`pipeline.zio` 保持零宿主依赖、全平台通吃。
   - **`libs/numa/` & `libs/rill/`（官方领域包）**：`numa`（数值/向量/张量，重算子对接 `contribs/tensor` 或 FFI Provider）、`rill`（CLI/应用框架）按独立包节奏演进。
   - **`libs/interop/`（外语互操作封装）**：在 `js.zio` 基础上统一承接 Python/C 互操作辅助库。
3. **同步收口目录卫生**：将根目录 `DESIGN.md` 迁入 `apps/site/`、`Dockerfile.zio` 迁入 `contribs/packaging/docker/`，`docs/plan/current.md` 历史验收日志归档，以及在 M2 规划 #75（发行记录与制品目录层）。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 `libs/pkg` 与 `libs/plugins` 迁入 `toolchain/`，开发态与安装态模块身份统一、无需构建期改写模块头
- [ ] #2 `libs/zio`、`libs/std`、`libs/numa`、`libs/rill`、`libs/interop` 职责与依赖边界写入 `docs/design/repository-structure.org`
- [ ] #3 `libs/zio` 承接纯 Zio `json` 与压缩 Effect 协议，并为 #71 流式 HTTP body 迭代确立宿主接口设计
<!-- AC:END -->

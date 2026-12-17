---
id: TASK-24
title: 剥离 zioge 编排与 archive 压缩依赖并拆分 vm/engine.rs
status: To Do
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - core
  - slimming
  - zioge
  - ffi
dependencies:
  - TASK-21
  - TASK-22
  - TASK-23
references:
  - langs/core/src/vm/engine.rs
  - langs/core/src/image/zioge.rs
  - langs/core/src/archive.rs
  - langs/core/src/archive_tar.rs
  - langs/core/Cargo.toml
priority: medium
type: task
ordinal: 240
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
在引导闭环解除且 #66 修复后，执行 `zio-core` 实体瘦身与模块化拆解：
1. **`zioge` 上移 Zio（并闭环 #74）**：Rust 内核仅保留 `heap-snapshot` / `heap-restore` 堆图序列化原语；将容器清单校验（补齐 #74 的 `:features`/`:target` 检查与 `save` provenance 旗标）、依赖图检查与资源编排迁入 Zio 工具链层。
2. **剥离 `zip`/`tar`/`flate2`**：移除 `zio-core` 中的 `archive.rs` 与 `archive_tar.rs` 强依赖，在标准库定义统一压缩 Effect/Protocol（Native 绑定 C-FFI/Rust Provider、Browser 绑定 `CompressionStream`、ESP32 按需裁剪），消除压缩库 CVE 升级对 ESP32 与浏览器 WASM 包的连带牵动。
3. **拆分 `vm/engine.rs` 与收敛测试目标**：将 478 KB（~10,049 行）的 `vm/engine.rs` 按职责拆分为 `dispatch`、`effects`、`calls`、`extent`、`gc_roots` 等子模块（单文件 ≤ 2,000 行）；将 `langs/core/Cargo.toml` 中 11 个零散 `[[test]]` 合同目标收归 `contracts` 单二进制。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 `zio-core` 移除 `zip`/`tar`/`flate2` 强依赖，ESP32 无需针对 `tar` 做特殊 `cfg` 绕过
- [ ] #2 `zioge` 编排与清单校验迁至 Zio 层，补齐 `:features`/`:target` 校验与 provenance 旗标并关闭 #74
- [ ] #3 `vm/engine.rs` 拆分为职责清晰的子模块，单文件控制在 2,000 行以内
- [ ] #4 `langs/core/Cargo.toml` 中 11 个常规合同测试并入 `contracts` 单二进制，`just verify` 全绿
<!-- AC:END -->

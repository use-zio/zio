---
id: TASK-19
title: 审查并迁移 ESP32 为平台目标探测（contribs/platforms/esp32）
status: Done
assignee: []
created_date: '2026-12-15T09:18:40Z'
updated_date: '2026-12-15T09:18:49Z'
labels:
  - platform
  - esp32
  - layout
dependencies: []
references:
  - contribs/platforms/esp32/README.md
  - docs/design/repository-structure.org
  - docs/plan/platforms.md
priority: medium
type: task
ordinal: 330
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
ESP32 不是 apps 下的应用，而是 riscv32imc-esp-espidf 编译目标/平台探测固件；按其平台归属迁到 contribs/platforms/esp32 并保持独立 Cargo workspace。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 apps/esp32 不再存在，contribs/platforms/esp32 路径依赖和脚本路径有效
- [x] #2 repository-structure、platforms、draft 与 current 文档引用同步
- [x] #3 acceptance.sh bash -n 与 host+WASM fixture 验收通过
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
已将 apps/esp32 迁至 contribs/platforms/esp32，更新 Cargo.toml 相对路径、README、acceptance.sh、.cargo/config.toml、repository-structure、platforms 与 draft；acceptance.sh bash -n 与 host+WASM fixture 验收通过，cargo metadata 通过。
<!-- SECTION:FINAL_SUMMARY:END -->

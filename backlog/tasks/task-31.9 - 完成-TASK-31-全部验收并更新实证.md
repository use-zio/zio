---
id: TASK-31.9
title: 完成 TASK-31 全部验收并更新实证
status: In Progress
assignee: []
created_date: '2026-12-27T11:23:03Z'
labels:
  - verification
  - book
  - platforms
dependencies:
  - TASK-31.1
  - TASK-31.2
  - TASK-31.3
  - TASK-31.4
  - TASK-31.5
  - TASK-31.6
  - TASK-31.7
  - TASK-31.8
references:
  - docs/plan/task-31-adr-027-evidence.md
  - docs/book/index.org
  - docs/plan/current.md
  - https://github.com/use-zio/zio/pull/114
parent_task_id: TASK-31
priority: high
type: task
ordinal: 319
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
对照原任务七项 AC 逐项登记新提交证据。区分旧测试脚本、可解析的容器、真实应用调用与编译固定点。保留 059892b 的历史失败和未测说明，另附修复后的结果。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 执行受影响的 Rust 与 Zio 合同、默认 QuickJS 下的 just test-org-syntax org_corpus --nocapture 和 just status-check，核清原先无 JS 配置的三项失败。逐个核对原有 12 个 planned 示例，把本任务已实现项转成真实正反例，不降低断言。
- [ ] #2 按需重建 Prelude 制品并验证源码一致。给出 PR #114 最新提交的必需 CI 结果及链接，明确仍未运行、跳过或失败的检查。
- [ ] #3 分别记录 Desktop、WASM/WASI 与 ESP32 证据。量测 16 KiB 短写与 ZBW2、峰值内存、每块复制量和跨界次数，验证 320 KB RAM、Flash XIP 和 DMA 生命周期。缺硬件时保留未完成项。
- [ ] #4 同步 ADR、稳定规范、Book 与 docs/plan，给出各阶段提交、命令和证据。子任务及原任务七项 AC 全部实际满足后才关闭 TASK-31。
<!-- AC:END -->

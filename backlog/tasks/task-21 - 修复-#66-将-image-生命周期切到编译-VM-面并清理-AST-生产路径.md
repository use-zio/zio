---
id: TASK-21
title: 修复 #66 将 image 生命周期切到编译 VM 面并清理 AST 生产路径
status: Done
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - core
  - vm
  - zioge
dependencies:
  - TASK-20
references:
  - langs/cli/src/commands.rs
  - langs/cli/src/image_lifecycle.rs
  - langs/core/src/image/mod.rs
  - langs/core/src/image/restore.rs
priority: high
type: task
ordinal: 210
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
经核验提交 `3e3e5f7`（`feat(vm): unify the control kernel on one VM face`，2026-12-10），GitHub Issue #66 所指的 `image` 生命周期 `bootstrap::eval_source` 调用点已全部切换为编译 VM 入口 `zio_core::bytecode::run_source`：
- `langs/cli/src/commands.rs`：`save_command` 与 `run_command`（2 处）
- `langs/cli/src/image_lifecycle.rs`：`run_command` 恢复钩子与 `--eval` 求值（2 处）

当前 `langs/cli/src/` 下已零 `eval_source` 残留，`bootstrap::eval_source` 仅保留给 Stage-0 引导与参考测试面。Issue #66 已核验关闭（`completed`），`TASK-24` 的 `zioge` 上移 Zio 前置依赖已解除。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 `langs/cli/src/commands.rs` 与 `langs/cli/src/image_lifecycle.rs` 中全部 `eval_source` 已于 `3e3e5f7` 切换为 `zio_core::bytecode::run_source`
- [x] #2 `langs/cli/src/` 下已核验无任何 `bootstrap::eval_source` 残留，生产入口统一走编译 VM（ADR-021）
- [x] #3 GitHub Issue #66 已附提交证据关闭（`completed`）
<!-- AC:END -->

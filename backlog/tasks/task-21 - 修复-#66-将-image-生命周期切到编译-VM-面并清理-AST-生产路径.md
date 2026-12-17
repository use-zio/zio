---
id: TASK-21
title: 修复 #66 将 image 生命周期切到编译 VM 面并清理 AST 生产路径
status: To Do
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
  - langs/core/src/image/mod.rs
  - langs/core/src/image/restore.rs
priority: high
type: task
ordinal: 210
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
解决 GitHub Issue #66：`zio image save` 与 `zio image run --eval` 仍通过 `bootstrap::eval_source` 走 Stage-0 AST 求值面，导致会话函数镜像往返丢失文档字符串、来源与修订身份，违背 ADR-021（VM 唯一权威）。

将 `langs/cli/src/commands.rs` 中 image 生命周期的 3 处 `eval_source` 调用点切为编译 VM 入口（`bytecode::run_source`），使会话函数以编译闭包形态入图并走既有 P1c 恢复路径，同时为后续清理 `interpreter.rs`（111 KB）与 `eval.rs`（93 KB）扫清障碍。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 `langs/cli/src/commands.rs` 中 image 生命周期的 3 处 `eval_source` 已全部切换为编译 VM 入口
- [ ] #2 `zio image save` → `zio image run --eval (describe-symbol 'f)` 往返保留 `:documentation`、`:source` 与修订身份
- [ ] #3 `image_contract` 与 `zioge_contract` 全量通过，Issue #66 关闭
<!-- AC:END -->

---
id: TASK-8
title: M1.1 迁移特殊形式 63 → 18 并清理剩余间接 perform 面
status: Done
assignee: []
created_date: '2026-12-15T08:35:31Z'
updated_date: '2026-12-15T15:53:05Z'
labels:
  - m1
  - language
dependencies: []
references:
  - docs/plan/current.md
  - docs/plan/status.md
  - docs/design/adrs.org
priority: medium
type: task
ordinal: 110
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
ADR-087 的目标是把特殊形式从 63 收敛到 18；当前 status.md 仍为 62/63，迁移尚未做。数量本身不是首发硬门，但必须排期并逐步保持等价合同，同时清理剩余间接 perform 面。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 给出特殊形式 63 → 18 的分步迁移清单与每步等价合同
- [x] #2 剩余间接 perform 面有对应测试或明确限制记录
- [x] #3 迁移不引入未采纳语义，历史行为证据保留
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-15 完成排期与 S0/间接 perform 收口（62→18 迁移实施仍为计划，未伪称完成）：新增 docs/plan/special-forms-migration.md（逐臂分类 + S0–S8 等价合同与删除条件）；校正 docs/plan/syntax-audit.md 计数为切换后 62 臂（defn/lambda 已退场、reexport 已入）；S0 镜像校准补 reexport 帮助行（langs/core/src/builtins/query.rs）与 DISPATCH_ARMS（core_special_forms_contract.rs，62 项）并新增 registry_dispatch_arms_match_mirror_and_help_table 反向一致性测试；effect_contract.rs 新增 2 项间接 perform 回归（dynamic-wind after hook 恢复两路径、native callback S1 边界）并记录剩余限制。

验证（Linux x86_64 开发测试档）：RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test contracts -- effect_contract:: core_special_forms_contract:: → 103 通过；-- core_special_forms_contract:: query_contract:: → 36 通过。未改语言语义；开放项 O1–O8 记录在迁移文档供后续裁决；docs/book 61 名清单未同步。

2026-12-15 补充：docs/book/syntax-reference.org 与 docs/book/07-vm-artifacts-roadmap.org 同步为 62 臂并在清单补入 reexport（历史 63/59 引用保留）；docs/plan/special-forms-migration.md 与 syntax-audit.md 书籍计数说明同步；just test-org-syntax 23 项通过、0 失败（子代理执行）。
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
63→18 已按当前树对账为 62→18 并给出分步等价合同清单；S0 镜像校准与间接 perform 测试完成；S1–S8 迁移实施留待后续，不冒充完成。
<!-- SECTION:FINAL_SUMMARY:END -->

---
id: TASK-16
title: 候选证据变化后同步 feature-matrix、roadmap、release 与 current
status: To Do
assignee: []
created_date: '2026-12-15T08:35:45Z'
updated_date: '2026-12-15T15:47:46Z'
labels:
  - docs
dependencies:
  - TASK-3
  - TASK-5
references:
  - docs/plan/README.md
  - docs/plan/current.md
  - docs/plan/feature-matrix.md
priority: low
type: docs
ordinal: 310
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
候选发行和异机证据产生后，需要同步特性矩阵、路线图风险行、发行文档和当前里程碑，并重新生成 status.md；保持源码/合同/实跑/发行四级证据不混淆。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 记录候选修订、归档摘要、外部 runner 与未测范围
- [ ] #2 同步 feature-matrix.md、roadmap.md、release.md、current.md
- [ ] #3 运行 tools/project-status.sh 重新生成 status.md 并通过 --check
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-15 部分同步（仍待候选发行证据）：已同步 TASK-8/9/11/12/13 的 dev-tree 证据到 docs/plan/current.md、feature-matrix.md、roadmap.md、platforms.md 与 docs/design/adrs.org（ADR-117/118），并重新生成 docs/plan/status.md 通过 --check。候选修订、下载归档、外部 runner 与异机证据仍缺，待 TASK-1/3/5 完成后补齐。
<!-- SECTION:NOTES:END -->

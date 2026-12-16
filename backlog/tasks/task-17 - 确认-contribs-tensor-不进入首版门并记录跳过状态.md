---
id: TASK-17
title: 确认 contribs/tensor 不进入首版门并记录跳过状态
status: Done
assignee: []
created_date: '2026-12-15T08:35:45Z'
updated_date: '2026-12-15T08:35:55Z'
labels:
  - m1
  - tensor
dependencies: []
references:
  - docs/plan/current.md
  - docs/plan/feature-matrix.md
priority: low
type: task
ordinal: 320
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
§11.1 已明确 contribs/tensor 不增加首版门；本轮 just verify release 因本机缺 torch 跳过且未计为通过，宣称该能力时再单独复跑。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 文档明确 contribs/tensor 不进入首版门
- [x] #2 release 档缺 torch 的跳过状态被记录且不虚报通过
- [x] #3 若以后宣称 tensor 能力，再在带 torch 环境单独复跑并留证据
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
§11.1 已明确 contribs/tensor 不增加首版门；当前 just verify release 因缺 torch 跳过且未计为通过；后续只在宣称 tensor 能力时单独复跑。
<!-- SECTION:FINAL_SUMMARY:END -->

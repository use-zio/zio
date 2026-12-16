---
id: TASK-15
title: 按 roadmap 推进 M2/M3/M4：AMOP、静态检查、调度与工具链自举
status: Done
assignee: []
created_date: '2026-12-15T08:35:45Z'
updated_date: '2026-12-15T15:53:05Z'
labels:
  - m2
  - m3
  - m4
dependencies: []
references:
  - docs/plan/roadmap.md
  - docs/plan/current.md
priority: low
type: task
ordinal: 250
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
M2/M3/M4 包括完整 AMOP/Assembly、流敏感静态检查、L1/L2/L3 多核与进程隔离、工具链 Zio 化与无 Rust 自举，均属于后续阶段，需按 roadmap 退出证据推进。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 按 roadmap 给出 M2/M3/M4 的阶段切分与前置证据
- [x] #2 每项能力有独立合同与真实目标运行证据后再标记完成
- [x] #3 不把 M2+ 目标冒充 M1 首发完成
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-15 完成阶段切分文档：新增 docs/plan/m2-m4-plan.md，按 roadmap §3/§5/§7-§9/§11-§12 拆出 M2（兼容回归、ADR-089 完整 AMOP/Assembly、ADR-093 Stage 2、ADR-092 L1/L2/L3、ADR-090 外部工具链）、M3（Stage 3 优化等价、ADR-099 工具链自举、Runtime Micro-ABI 冻结）、M4（原生后端、无 Rust 独立自举）；每切片刻录前置、所需独立合同、真实目标运行证据、非目标/现状，并明确 M2+ 不是 M1 首发证据、任何能力须有独立合同+真实目标实跑才可标记完成、ADR-100-116 仍为提议需先裁决。

现状如实标注：M1 必达链尚未闭环，M2/M3/M4 均未开始；本任务只落阶段切分与证据纪律，不宣称 AMOP/静态检查/L1-L3/工具链自举已实现。已记录开放歧义：Runtime Micro-ABI 冻结签章形式/责任人/载体待设计侧明确；tooling-selfhost 七目标探针与 M3 平台范围分别引用。
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
M2/M3/M4 阶段切分、前置证据与完成判定纪律已落盘；不冒充任何 M2+ 能力已完成，也不混入 M1 首发证据。
<!-- SECTION:FINAL_SUMMARY:END -->

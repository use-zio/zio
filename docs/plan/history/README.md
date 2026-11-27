# 历史材料

本目录保存文档职责重整前的设计、实现教程、规划和验收原文。原文中的“当前”“本轮”“已实现”等均属于原记录的时间语境，不是今天的规范或新验证。链接随新目录迁移；源文中的决定和数字不因归档而被改成新证据。

当前入口见[语言设计](../../design/index.org)与[实现计划](../README.md)。旧决策编号见 [ADR 来源映射](adr-migration.md)。

## 架构复位前的实施材料

- [0.3 发行切片](release-0.3.md)、[0.4 战役](0.4-campaign.md)、[0.7 候选交付](next-release-zioge-live-site.md)与 [CL／多值工作线](language-semantics-track.md)。
- [原实现基线](implementation-baseline-2026-11.md)、[原实施路线图](roadmap-2026-11.md)、[WP 工作包](work-packages-wp-series.md)与[原特性矩阵和历次验收](feature-matrix-before-architecture-reset.md)。
- [SICP 审核整改](audit-remediation.md)、[原文档重整验收](documentation-reorganization.md)与[原静态站部署说明](deployment-static-site.md)、[旧发行说明](release-before-architecture-reset.md)。

## 材料类别

- `design/`：重写前的语言地图、架构、ADR、ZOS、执行、探索、元数据和术语文档；原语法参考与旧决策图JSON。
- `specs/`：原 `docs/superpowers/specs/` 的日期化规格与评审，保留原提案及验收语境。
- `plans/`：原 `docs/superpowers/plans/` 的实施计划和历史工作包。
- `book/`：旧解释器实现教程十五章及原目录；Rust代码摘录和旧阶段不是新语法手册。
- [旧路线图](roadmap.md)、[生态草案](ecosystem-roadmap.md)、[旧任务镜像](zio-task-list.md)：仅供追溯，不按旧勾选开工。
- [旧D编号草案](language-design-decisions.md)、[生态评审](language-ecosystem-review.md)、[旧方向记录](project-direction.md)、[合成计划](synthesis-plan.md)。
- [语法参考迁出记录](reference-notes.md)：从手册移出的实现说明与历史验收；完整原文另存 `design/`。
- [旧博客目录](blog-index.md)：原系列介绍与文章安排。

旧 HTML 决策图与 receipt 未随源树保存，相关历史阅读链接指向已保存的 JSON 图源；不创建假页面或伪造收据。相邻仓库的本机路径保留为来源文字，不要求本仓库提供这些外部 checkout。

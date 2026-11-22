# Zio 实现规划入口

这里回答“从什么证据出发，下一步实现什么，怎样验收”。后续 agent 先读本页，再从[工作包](work-packages.md)选择真实前置已满足的一项；不再按历史文档中的勾选、旧估时或旧版本号开工。

## 下一版本重构

- [0.7 候选交付](next-release-zioge-live-site.md)按顺序执行：先[实现并验收 CL 原生语义与 Multiple Values（L1/L2）](language-semantics-track.md)，不能停在 ADR；再用新版 runtime 完成 [P7-a 站点交付闭环](next-release-zioge-live-site.md#114-p7-a-交付闭环)，继续后续站点工作包。
- [官网星图设计](../design/site-star-map.org)及[星图首轮实现与验收](next-release-zioge-live-site.md#星图首轮实现与验收)是新版界面的交接入口。

## 阅读顺序

1. [语言地图](../design/language-map.org)、[架构](../design/zio-architecture.org)与[ADR](../design/adrs.org)：定义语言及设计决定，不报告实现进度。
2. [实现基线](implementation-baseline.md)：当前可确认的机制、遗留风险和证据边界。
3. [路线图](roadmap.md)：依赖阶段与并行边界。
4. [工作包](work-packages.md)：输入、目标文件、前置、行为验收与交付物。
5. [性能与可靠性测量](benchmarks.md)：优化前统一测量口径。

[构想详解与实测计划](language-design-chapters.md)安排语言设计章、运行时特性章和官网可重复运行的实验。

## 谁记录什么

| 入口 | 职责 |
| --- | --- |
| [特性矩阵](feature-matrix.md) | 实现证据账本；分别记录源码存在、合同测试、当前实跑、发行验证，不以一个 Stable 标签代替四项证据 |
| [生成清单](status.md) | 工具生成的仓库数量快照；不是完成度或质量评分 |
| [发行](release.md) / [部署](deployment.md) | 发行和运维操作、历史证据与未完成验收 |
| [本轮文档重整](documentation-reorganization.md) | 文档归属、迁移规则、集成验收边界 |
| `history/` | 旧规划、旧规格、旧教程与改写前设计全文；只作历史来源，不是当前执行入口 |

仓库内规划以本目录为入口；设计决定只写入 `docs/design/adrs.org`。ADR 的“已采纳”不等于代码已经交付，文档新语法的“建议”也不等于语言已采纳。语法教学见 [book](../book/index.org)，设计推导见 [blog](../blog/index.org)。

## 执行与证据纪律

- 开工时读取对应设计和实际文件，核对前置证据；先按仓库规则分析实现符号的影响，再修改代码。设计未定的语义先做设计工作包，不把猜测固化为 API。
- 工作包编号 `WP-*` 是仓库切片，不冒充 paca 的任务编号或状态。当前会话没有挂载 paca，未读取、未更新任何在线任务；旧 `ZIO-*` 编号仅用于追溯[历史任务](history/zio-task-list.md)。paca 可用时按项目 `84831034-2dfc-4d7b-8983-a2e2027d6530` 关联真实任务 ID、依赖和验收证据，不凭旧镜像回填 Done。
- 一次交付必须包含可运行行为、受影响调用方、测试、示例和文档同步；不提交 stub、空适配器、假成功或仅供展示的 API。没有实跑的项明确写“未运行／待验收”。
- 验收记录包含日期、revision 与工作区限定、OS/CPU、工具版本、profile、完整命令、退出码、关键结果及适用边界。源代码和历史测试数不证明本轮通过，比例、LOC 或拍脑袋估时不作为完成条件。
- 更新实现证据时追加有日期的记录，不把历史数字重写成新结果。当前迁移保留旧矩阵和旧验收全文，旧文档内的“当前”“已验证”仅相对其原始日期成立；遇到冲突，先看本目录的新基线，再核实实现，不恢复旧的多执行面权威。
- 本轮重整文档与其站点／装配路径，不改变 runtime 行为、不提交。实际集成验收及环境限制见[重整记录](documentation-reorganization.md#本轮集成记录)。

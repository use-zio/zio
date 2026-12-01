# Zio 实现规划入口

先读[架构复位与工程化计划](architecture-reset.md)，按其中的阶段门与工作包推进。当前版本基线是 0.7.3，发行状态见[发行说明](release.md)。

| 入口 | 职责 |
| --- | --- |
| [语言设计](../design/index.org)与 [ADR](../design/adrs.org) | 语言、架构和已采纳决定；各主题的文档所有者见[所有权矩阵](architecture-reset.md#512-文档所有权)。 |
| [实现基线](implementation-baseline.md) | 按子系统索引实现和合同，标记下一阶段缺口。 |
| [路线图](roadmap.md)与[工作包入口](work-packages.md) | 阶段前置、切片选择与验收要求。 |
| [v0.8 语言标准与场景验证计划](v0.8-program.md) | 语言标准、CLI、场景 example、rill 自构建、registry 站与 ESP32 固件的六条线与阶段门。 |
| [v1.0 核心语义冻结实施计划](v1-core-freeze-program.md) | 依据 ADR-087 推进彻底 Lisp-2、统一效应控制内核、`/` 路径模块、外语模块、Shape 层与特殊形式瘦身（59→18）的分阶段计划与合同门。 |
| [语言地基战役蓝图](foundation-program.md) | 批次二之后的四波完整计划（语义内核→表示层三互锁→开放与边界→自描述与合同冻结）与 B 轨互锁合同。 |
| [ESP32 里程碑 A 存档](esp32-milestone-a.md) | `zio-core` 交叉编译到 `riscv32imc-esp-espidf` 的环境、std 补丁与待合入清单。 |
| [特性矩阵](feature-matrix.md) | 实现证据，分别记录源码、行为合同、本轮实跑与发行验证。 |
| [生成清单](status.md)与[基准方案](benchmarks.md) | 工具生成的仓库数量与统一测量口径。 |
| [发行](release.md)与[部署](deployment.md) | 版本、产物、运维入口及其验证。 |
| [历史材料](history/README.md) | 旧规划、规格、验收和改写前全文。 |

开工时先查 ADR 与实际调用链。语义尚未决定时先写决定，行为改动增加相应合同。验收记录应包含日期、修订与工作区状态、环境、命令、退出码和未测范围。

本轮未挂载 paca，仓库内证据尚未同步到在线项目 `84831034-2dfc-4d7b-8983-a2e2027d6530`。可用时按已有任务关联，旧编号仅用于历史追溯。

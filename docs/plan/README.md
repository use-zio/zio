# Zio 实施规划入口

`docs/plan/` 只保留三份活文档与七份参考文档。当前版本基线见 [release.md](release.md)，发行状态与运维入口见 [deployment.md](deployment.md)。

## 活文档

| 文档 | 职责 |
| --- | --- |
| [路线图](roadmap.md) | M0–M4 总路线与退出门禁；旧并行计划的唯一收敛处 |
| [当前里程碑](current.md) | M0/M1 任务台账、验收状态与已知债务 |
| [生成清单](status.md) | `tools/project-status.sh` 生成的仓库计数（不要手改） |

## 参考文档

| 文档 | 职责 |
| --- | --- |
| [特性矩阵](feature-matrix.md) | 实现证据：源码、行为合同、实跑与发行验证 |
| [语法审计](syntax-audit.md) | 63 个特殊形式与 reader 形式的规范/手册/实现对照、缺口与冗余 |
| [平台与目标矩阵](platforms.md) | 构建目标、语言面/适配器边界、IO profile、产物分层与 ESP32 编译门 |
| [工具自举缺口](tooling-selfhost.md) | zio-lsp/zio-mcp 的独立发布现状与 Zio 化所需的宿主 seam |
| [基准方案](benchmarks.md) | 统一测量口径与工作负载分层 |
| [发行](release.md) | 版本、产物与发布流程 |
| [部署](deployment.md) | 运维入口及其验证 |

## 文档所有权

新建文档前先对号入座：现有文档升级为权威、只作历史、还是删除。每个主题只有一个 active 入口：

| 主题 | 权威入口 | 配套材料 |
| --- | --- | --- |
| 语言语义 | [语言标准与构想](../design/language-standard.org)，采纳状态见 [ADR](../design/adrs.org) | [语言参考](../book/language-reference.org)解释可用语义，[ZOS](../design/zos-spec.org)持对象系统细则；动机与代价见[设计动机与取舍](../design/language-rationale.org) |
| Runtime | [系统架构](../design/zio-architecture.org) | [执行合同](../design/eval-pipeline.org)持执行细则，[zioge](../design/zioge.org)持镜像合同 |
| 分发包与工程交付 | [包设计](../design/packages.org) | [FFI](../design/ffi.org)持互操作合同；manifest、lock、target 新决策落实为 ADR |
| Web 与 Explorer | [统一探索协议](../design/exploration.org) | [官网星图设计](../design/site-star-map.org)持展示与导航；SSR 部署入口见[部署](deployment.md) |
| 实施与证据 | 本目录（[roadmap](roadmap.md) + [current](current.md) + [status](status.md)） | 实跑记入[特性矩阵](feature-matrix.md)，发行记入[发行](release.md) |

## 纪律

开工先查 ADR 与实际调用链；语义未决先写决定，行为改动先加合同。验收记录包含日期、修订与环境、命令、退出码和未测范围；工程入口统一走 `just`（`just check` / `just test` / `just verify <profile>`）。历史全文（旧计划、验收碎片）在 git 历史（`5f84d33` 及之前）与项目 Notes 冷备份中，不在仓库内。

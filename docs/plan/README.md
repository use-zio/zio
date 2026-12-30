# Zio 实施规划入口

`docs/plan/` 是实现与证据的唯一权威面：路线、当前工作、行为证据、发行与平台合同都在这里。语言语义与已采纳决定在 [`docs/design/`](../design/)。

## 活文档

**当前优先级**：[Zio 目标调整与 AMOP 推进报告](amop-priority-report.md)。语言核心先验证基础 AMOP，交付线并行修复发行与文件 IO；完整 AMOP 与 Assembly 是 M2 首项语言工作。接手时从报告的 A0、R0、I0 中选一项。

| 文档 | 职责 |
| --- | --- |
| [路线图](roadmap.md) | [0.0.1 到 0.1.0 的任务和退出证据](roadmap.md#31-从-001-到-010)、[1.0 稳定目标](roadmap.md#32-从-010-到-10)、独立自举和架构提议 |
| [v0.1.0 收敛与预发布作战计划](v0.1-convergence-and-release.md) | 特殊形式 61→18、Rust 内建迁 Zio、Prelude/官方电池库与 FFI 范例、预发布演练分步 Cut 路线 |
| [当前里程碑](current.md) | M1 工作包台账、IO/FFI 可用性门、ADR-020 采纳承诺、冲突提案、风险登记、2026-12-21 收口切片与线上 Issue 同步台账、历史证据 |
| [任务板](../../backlog/) | Backlog.md CLI 管理的可执行任务清单；用 `backlog task list --plain` 或 `backlog board` 查看，任务 Markdown 不手工编辑 |

## 首版判定口径

首版必达面只有一条链：**一个具名 Native 目标（首选 Linux x86_64）的干净安装 → 多模块开发与诊断 → 锁依赖断网构建 → 异机运行**，加上基础可靠文件 IO、可下载的 [ADR-020](../design/adrs.org#adr-020) C 宿主 SDK，以及字节码 VM 唯一权威面（[ADR-017](../design/adrs.org#adr-017)）与三阶段自举正确性等质量门。并发 TLS/HTTP、JS/Python/C 出站全套、macOS/Windows、Browser WASM/WASI、Rust 宿主嵌入是**按项声明的发行门**：要宣称就必须验证，不宣称不阻断首发。详见[路线图 §4](roadmap.md#4-首版最小工程闭环必达链)与[当前里程碑 §2](current.md#2-m1-退出条件与必达链)。

先看[下一批可独立验证的工作](current.md#32-下一批可独立验证的工作)与[2026-12-21 收口切片与线上 Issue 同步](current.md#12-2026-12-21-设计评审收口切片与线上-issue-同步)。远期生态提案见 [rfcs.org](../design/rfcs.org)，不改变本节首版判定。

## 参考文档

| 文档 | 职责 |
| --- | --- |
| [特性矩阵](feature-matrix.md) | 实现证据：源码、行为合同、实跑与发行验证；含三轴状态与未闭合风险行 |
| [平台与目标矩阵](platforms.md) | 构建目标、语言面/适配器边界、IO profile、产物分层、ESP32 编译门与各平台证据要求 |
| [基准方案](benchmarks.md) | 统一测量口径与工作负载分层；release 性能基线的唯一入口 |
| [发行](release.md) | 版本与 edition 政策、组件族、产物与发布流程 |
| [生成清单](status.md) | `tools/project-status.sh` 生成的仓库计数（不要手改） |
| [语法审计](syntax-audit.md) | 62 个特殊形式与 reader 形式的规范/手册/实现对照、缺口与冗余 |
| [工具自举缺口](tooling-selfhost.md) | zio-lsp/zio-mcp 的独立发布现状与 Zio 化所需的宿主 seam |
| [M2–M4 阶段切分](m2-m4-plan.md) | 由路线图派生的 M2/M3/M4 能力切片、前置合同与真实目标证据要求（不含实现声明） |
| [部署](deployment.md) | 运维入口及其验证 |

## 三轴状态口径

同一件事的三个维度分开记，不互相冒充（[ADR-026](../design/adrs.org#adr-026) 记录的原则）：

| 轴 | 取值 | 含义 | 记在哪 |
| --- | --- | --- | --- |
| 决策状态 | 提议 / 部分采纳 / 已采纳 / 被替代 | 适用条款和替代范围 | [ADR 主题索引](../design/adrs.org#decision-map) |
| 稳定性 | 稳定 / 实验 | 程序可依赖的语义 | [规范条款](../design/spec/00-conventions.org)，[特性矩阵](feature-matrix.md) 汇总产品口径 |
| 实现与验证 | 源码存在 / 有合同 / 当轮实跑 / 发行验证 | 本仓库当前证据到哪一级 | [特性矩阵](feature-matrix.md)、[当前里程碑](current.md) |

「已采纳待实现」只表示决定成立，**不表示实现完成**；「源码存在」不表示「有合同」，「有合同」不表示「当轮实跑」。计划类内容只写在本目录，`docs/design/` 与 `docs/book/` 不放进度与验收记录。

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

本目录的活计划在 2026-12-13 重写过一次：重写前的阶段划分、M0/M1 工作包措辞与验收记录作为**历史范围**保留在 [当前里程碑](current.md#历史范围已归档保留证据) 与 git 历史中，重写只调整计划的组织与口径，不抹掉已发生的证据。

paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530` 当前无可用连接器，本目录未同步，不据其状态推断任何实现结论。

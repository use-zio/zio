# Zio 总路线图

本文件是 `docs/plan/` 唯一的路线图活文档。此前的并行计划（architecture-reset、v0.8-program、foundation-program、implementation-baseline、work-packages、v1-core-freeze-program）已收敛；现行裁决以 [ADR-087](../design/adrs.org#adr-087)（全文 [drafts/adr-087-v1-core-freeze.org](../design/drafts/adr-087-v1-core-freeze.org)）、效应内核修订 [ADR-088](../design/adrs.org#adr-088)（全文 [drafts/adr-088-effect-kernel-v2.org](../design/drafts/adr-088-effect-kernel-v2.org)）、ZOS/AMOP 与双轨装配 [ADR-089](../design/adrs.org#adr-089)、外语块与工具链收敛 [ADR-090](../design/adrs.org#adr-090)、Effect-First IO [ADR-091](../design/adrs.org#adr-091)、四级分层调度 [ADR-092](../design/adrs.org#adr-092)（全文 [drafts/adr-092-tiered-scheduling.org](../design/drafts/adr-092-tiered-scheduling.org)）、Lisp 原生渐进类型系统 [ADR-093](../design/adrs.org#adr-093)（全文 [drafts/adr-093-lisp-native-type-system.org](../design/drafts/adr-093-lisp-native-type-system.org)）、版本化 C 嵌入与原生包装信任边界 [ADR-094](../design/adrs.org#adr-094) 以及记录长期原则的 [ADR-095](../design/adrs.org#adr-095) 为准。

当前执行状态与任务台账见 [current.md](current.md)，生成计数见 [status.md](status.md)，行为证据见 [feature-matrix.md](feature-matrix.md)，发行政策见 [release.md](release.md)。

## 1. 版本轴与 edition 轴

### 版本轴（发布）

```
v0.1.0 通用编程底座 → v1.0 全栈生态 → v1.5 自举前置（去 Rust 重依赖）→ v2.0 独立自举（零 Rust）
```

首版定为 `v0.1.0`，以通用编程底座作为正式起点。`0.2–0.7.5` 探索期的历史提交、旧 Release 与 Tag 的清理仍按首发收尾计划执行：先做本地 `git bundle` 冷备份，再另行确认。版本号本身只表示发行批次，不承担语义兼容承诺——语义变更走 edition。

### edition 轴（语义兼容）

| 载体 | 含义 | 首版状态 |
| --- | --- | --- |
| 发布版本号（`Cargo.toml` `[workspace.package] version`，当前开发基线 `0.0.1`） | 发行批次与制品身份 | `v0.1.0` 是里程碑决定，只在专门的 release MR 里 bump |
| 包级 `edition`（包声明 `(edition 1)`，锁文件 schema 2 的 `:edition` 字段） | 一个包采用的语义面版本；不同 edition 的包可混合依赖 | `edition 1` 已实装并有合同（历史记录：包管理 37/37、模块头 26/26、锁冻结与 `pkg verify` 离线复验） |
| 破坏稳定语义的显式 Edition | 任何改变已稳定语义的动作必须落到新的 edition 上，不得借版本号隐式生效 | **原则已采纳（ADR-095）**；双 edition 共存与旧 edition 退役细则待定（见 [current.md §7.2](current.md#72-待决提案需-adr尚未决定) P1）。[ADR-096](../design/adrs.org#adr-096) 与 [ADR-097](../design/adrs.org#adr-097) 只批准**它们明确列举的语法方向**的一次性切换（见 [current.md §1.1](current.md#11-adr-096097-的一次性语法切换)）：不加 edition 编号、不并存旧形态、同批同步合同／工具／示例并清除旧实现；本次 ADR-096/097/098 迁移验收已完成（完整发布档 12 gate PASS／0 FAIL／0 SKIP，门禁与证据见 current.md §1.1），不等同于 M1 退出，尚未对外发布 |

规则：

- 版本号升级不自动作废任何语义；edition 升级不自动改写任何数值或错误语义。
- 破坏已稳定语义 → 新增 edition → 旧 edition 继续可读可跑，直到该 edition 的退役决定显式做出。
- ADR-096/097 的一次性切换只覆盖它们明确列举的语法方向（ADR-096 的 S1–S7 与 ADR-097 收编的多分支参数表、读法唯一化），不产生新 edition 编号（`edition 1` 仍是唯一语义面）。切换一次做完，不留别名、双解析器或隐式回退，不以历史形状兜底；同批同步行为合同、工具链与示例，并删除旧实现；切换在普通 MR 落地并先于发行合入。切换前核实对外承诺，不能静默重解释已承诺的程序或制品。冻结对其余开发改动仍然有效。
- 本文件不宣称任何 edition 已发布，`edition 1` 是当前唯一的语义面。

## 2. 冻结与冻结例外

首版期间语义面处于**冻结**：不新增语言特性、不改已稳定的可观察语义。冻结的实体是「稳定语义面」，不是整个仓库。

| 冻结对象 | 冻结口径 | 例外通道 |
| --- | --- | --- |
| 已稳定的语言语义（三相等谓词、Lisp-2 命名、精确数值、续体与效应路径、模块与锁） | 改变即破坏，必须走新 edition | 仅接受修 bug：先写红合同再改，且不改变既有合同的期望 |
| 首版 IO/FFI 合同面（流操作语义、值交接、权限与授权） | 同上 | 同上 |
| 运行时实现（VM、编译器、宿主后端） | **不冻结** | 重写、替换实现、换后端都允许，只要同一批行为合同保持绿 |
| 工具链与发行装配（CLI、包管理、LSP/MCP、构建与打包脚本） | 不冻结 | 允许新增门与产物形态 |
| 特殊形式数量、宏层形态 | 目标 63 → 18（ADR-087 决定 7），当前仍为 63 | 收敛是**迁移**而非新增：以宏等价替换时，行为合同必须同时证明两形一致 |

冻结口径覆盖**全部**新特性；[ADR-096](../design/adrs.org#adr-096) 与 [ADR-097](../design/adrs.org#adr-097) 只对**它们明确列举的语法方向**给出一次性切换的例外（见 [current.md §1.1](current.md#11-adr-096097-的一次性语法切换)），不是对开发基线的整体解冻。该切换仍须同批同步行为合同、工具链与示例，并清除旧实现。

冻结期内的「必须先有决定」规则：任何语义变更先写进 `docs/design/adrs.org`（注明提议/已采纳/被替代与理由），再动实现。实现细节（函数名、内部结构、性能优化）不需要 ADR，但需要合同。

## 3. 阶段依赖与退出

阶段之间是**硬依赖**：上一阶段的退出门未全绿，下一阶段不启动实施。

```
M0 瘦身与工具链 ──▶ M1 v0.1.0 通用编程底座 ──▶ M2 v1.0 全栈生态 ──▶ M3 v1.5 自举前置 ──▶ M4 v2.0 独立自举
```

| 阶段 | 依赖（须先绿） | 退出判据 | 平台范围 |
| --- | --- | --- | --- |
| **M0** | — | 首版语法文档定稿；`just check` < 2 min；`just verify <profile>` 产出单份 `target/reports/latest.{md,json}`；CI 各 job 走 `just` | Linux Native CI + WASM 构建 |
| **M1：v0.1.0** | M0 门禁全绿 | 必达链（§4）全绿：一个具名 Native 目标的 CLI 多模块锁依赖断网构建与异机运行、基础可靠文件 IO、ADR-094 C 宿主 SDK 可下载并可调用；质量门（单一 VM 语义、三阶段自举正确性、首版行为合同）全绿。**按项声明**的并发 TLS/HTTP、其余平台、全套出站 FFI 各自作为可宣称的发行门，不宣称则不阻断（§4）。 | 默认 Linux x86_64 完整证据；其余平台与能力按 §4 的声明门各自取证（[platforms.md](platforms.md)） |
| **M2：v1.0** | M1 门禁全绿 | ADR-089 完整 AMOP + 完整 `Assembly`；ADR-092 L1/L2；ADR-093 Stage 2 静态检查器；ADR-090 外部工具链收敛与静态制品摘要冻结 | Native 多核与多进程；集群传输限 Native |
| **M3：v1.5** | M2 门禁全绿 | 除最小 VM Runtime 外工具链 100% Zio；优化开关两侧对 `+`/`-`/`*`/取负/`recur`/FFI 整数范围的值、类型与溢出条件 100% 等价；Runtime Micro-ABI 冻结签章 | Native x86_64/ARM64 + WASM |
| **M4：v2.0** | M3 等价性合同与 Micro-ABI 冻结 | 无 `rustc`/`cargo` 的干净环境从引导种子构建编译器、运行时与发行工具，并达到规范化固定点；全量语言/数值/并发/安全合同绿 | Linux/macOS/Windows Native（x86_64/ARM64）+ WASI/Browser WASM |

每阶段内的顺序约束：

- 内核优先。语义面先于实现机制，机制可重写。
- 字节码 VM 是唯一语义权威面；Stage-0 AST 求值器只保留自举前端所需最小子集（ADR-087 铁律 1）。
- 行为改动合同先行（红 → 绿）；验收纪律见 [AGENTS.md](../../AGENTS.md)。
- 性能测量走 [基准方案](benchmarks.md)，不在没有基线时承诺倍率。

## 4. 首版最小工程闭环（必达链）

v0.1.0 的**必达**面收敛为一条闭合链，只承诺一个具名 Native 目标（首选 Linux x86_64；其他目标见 §5「按项声明」）：

```
干净安装 → 多模块开发与诊断 → 锁依赖断网构建 → 独立分发异机运行
```

| 必达项 | 用户可见动作 | 退出证据 |
| --- | --- | --- |
| 具名 Native 目标（默认 Linux x86_64） | 从发行归档解包即得可用的 `zio`，标准库齐备 | 发行树内跑通下面的「首版必达验收工程」；不从 checkout 取任何文件 |
| 多模块开发与诊断 | 写多模块项目，用 REPL/脚本/`zio fmt`/诊断工作 | 模块与宏卫生合同、格式化幂等、诊断可追到源码 |
| 锁依赖断网构建 | `zio pkg install --offline --frozen` 后按锁文件构建 | 断网复跑字节一致；缺包、摘要不符、篡改、悬边依赖被具名拒绝且锁字节不被改写 |
| 独立分发异机运行 | 制品在**无源码、无原缓存、无 checkout** 的另一台机器上运行 | 该目标的实跑记录（值、结构化错误、输出逐字节） |
| 基础可靠文件 IO | 打开、读写、关闭、原子写与取消 | 语义逐项标注；独占句柄恰好关闭一次；提交前取消保旧文件 |
| ADR-094 C 宿主 SDK | 外部宿主下载 SDK，编译链接并直接调用导出 v0.1 制品 | 可下载产物 + 打包树 `cc` demo；头文件与运行库同批发布 |

**质量门（必达，与发行面无关）**：生产入口共享单一 VM 语义；三阶段自举固定点正确性（非性能）；首版行为合同（Lisp-2、效应内核、模块与锁、三相等）保持绿。这些门的证据要求与 [基准方案](benchmarks.md) 分开，不用速度数字替代；各项的用户可见稳定性仍以[特性矩阵](feature-matrix.md) 的三轴状态为准，不因质量门通过就改标为 Stable。

**首版必达验收工程（1 项）**：多模块 CLI 工具，从发行树启动，按锁文件离线构建，流式处理文件并运行已授权子进程；原子写在提交前取消时保留旧文件、提交后只暴露完整新文件。必须在同一真实项目上补齐锁的负例（[§6](#6-已知风险登记首发阻断项优先) R1、R2）：缺锁、缺依赖、篡改摘要三类拒绝；并补无源码、无原缓存的异机正例。互操作面必达的部分是 **C 宿主 SDK 直接调用**（R3）；Rust 宿主调用保留为合同证据。

**按项声明的发行门（要宣称才验，不宣称就不是首发阻断）**：

| 声明项 | 宣称时的证据要求 |
| --- | --- |
| 并发 TLS/HTTP 服务与客户端 | 该目标上 TCP/TLS/HTTP 合同全绿；慢连接不阻塞同 VM 其他任务；取消只释放一次，迟到完成不复活 |
| JS / Python / C 出站全套 | 真实第三方包离线安装与断网运行；缺包/摘要不符/未授权具名拒绝 |
| 其余 Native 平台（macOS/Windows） | 该平台本轮构建与实跑记录，含基础文件 IO 与锁链 |
| Browser WASM / WASI | 该目标制品与实跑记录；WASI 的 preopen+grant 双门；产物不依赖 checkout（R4） |
| Rust 宿主嵌入（CLI 外） | `Session`/`ModuleSession` 合同与宿主实跑 |

合同与工程为这些声明项保留，**不因未宣称而删除**；未宣称的能力不得在文档、站点或发行说明中写成已支持。已采纳 ADR 的首发义务（ADR-087/088/089/090/091/092 L0/093/094 C 宿主嵌入）仍按 [current.md](current.md#6-adr-094-采纳承诺不得静默取消) 执行；ADR-094 的原生包装运行时装载仍是提议。

已采纳 ADR 与必达链的关系写清楚，避免「所有门」互相冒充：ADR-087/088/089/093 的语言语义与 ADR-090 的 Reader 零执行属于**质量门**；ADR-091 的流语义与 ADR-092 L0 的 Reactor 交接属于**基础可靠文件 IO**（必达）；ADR-094 的 C 宿主嵌入（A1–A5）必达，原生包装运行时装载（A6）仍是提议。

**实施顺序**：K0 内核审定（语义面与三个质量门）→ B0 七域基线（锁链、文件 IO、C 宿主 SDK、模块诊断、VM 语义、自举正确性、FFI 边界）→ 按证据重写或修复 → 发行。没有 B0 基线就没有「按项声明」的资格。

首版范围之外（明确不承诺）：多核多进程调度、分布式、完整静态类型检查器、原地自举、原生包装包的运行时装载、ESP32 实板。这些在 §5 分层列出，并各自给出证据要求。

## 5. 能力分层清单与证据要求

三档分层：**首版必达**（§4 的必达链与质量门）、**按项声明**（§4 的发行门，宣称才验）、**可选目标与实验/长期**（不承诺时间表，只承诺不破坏）。

### 5.1 可选目标（首版后）

| 能力 | 前置 | 证据要求 |
| --- | --- | --- |
| ADR-092 L1 多核多线程 | M1 全绿 + ADR-089 完整分派失效合同 | 多核计算吞吐扩展（按 [基准方案](benchmarks.md) 口径）；活动 Fiber 线程亲和；`transfer!` 活别名/切片/借用失败保原所有权；仅 Native |
| ADR-092 L2 多进程隔离 | L1 | 不可抢占原生/FFI 死循环被 `SIGKILL` 硬隔离回收，主控与同池其他任务无损；Shm 往返零损坏；子进程越权被 OS 与能力集拒绝 |
| ADR-092 L3 分布式 | 最小 `Assembly` + `.zioge`/`.zioc` 摘要与消息契约冻结 | 固定种子确定性复现丢包/乱序/租约重试；摘要不匹配拒绝执行；相对 TTL 传播与权限衰减合同绿 |
| ADR-089 完整 AMOP 与完整 `Assembly` | M1 基础 AMOP | 在途调用保旧版本；热身后增删方法/组合替换/类重定义立即失效去虚化 |
| ADR-093 Stage 2 渐进静态检查器 | M1 Stage 1 | `:effects ()` 开放调用拒绝、深处理正例、浅处理二次外泄拒绝；可变槽与类/协议变更后证人失效拒收；LSP 集成 |
| ADR-090 外部工具链收敛 | ADR-090 已落地 Reader 面 | 完整编译输入内容寻址缓存；命中仍复核授权与摘要；离线制品可跑 |
| ADR-093 Stage 3 特化 / M4 原生后端 | Stage 2 + Micro-ABI | 优化开关两侧值、类型与溢出条件 100% 等价 |

### 5.2 实验与长期（不承诺时间表）

| 能力 | 当前口径 | 兑现前必须具备的证据 |
| --- | --- | --- |
| 原生包装包的运行时装载（ADR-094 后半部分） | **提议**，首版按 ADR-082 的构建期包装 | 平台装载器合同：在任何原生代码（含装载器构造函数）运行前验证目标、ABI 与实际字节；不可保证的平台改走预链接注册 |
| 通用语言适配器 / 外语引擎通用协议 | 提议 | 引擎适配器合同：版本化宿主协议 + 统一值/句柄/错误/能力矩阵；当前 QuickJS 与浏览器族是各自 profile，不等于通用适配器 |
| 进程治理与插件市场 | 提议 | 独立的进程授权模型与可审计授权记录 |
| 数值/科学 API、pipeline 编译期扩展 | 提议 | 精确性合同与基准口径先定 |
| ESP32 / MCU | **仅编译可行性线**，不是已支持硬件 | 实板串口记录、Flash/RAM/堆/栈/时间/看门狗安全态与更新恢复测量；QEMU 记录不构成支持声明 |
| 零 Rust 独立自举（v2.0） | 长期 | 无 Rust 环境从引导种子重建并达到固定点；全量合同绿 |

### 5.3 明确不做（首版）

不新增语言特性；不把 ESP32 写成已支持 target；不把实验面写成稳定 API；不以「源码存在」冒充「已验证」；不承诺任何倍率或「比某语言快 N 倍」。

## 6. 已知风险登记（首发阻断项优先）

这些是**已定位但未闭合**的问题，登记在此以免被历史记录或旧计划悄悄取消。R1–R3 与必达链直接相关；R5、R6 决定基础文件 IO 的成立表述；R4 只在宣称 WASI 时生效；R7 决定必达工程的证据等级。

| 编号 | 风险 | 现状与证据 | 首发要求 | 归属 |
| --- | --- | --- | --- | --- |
| **R1** | **bundle 向量形导入漏检**：`zio build` 的模块依赖扫描只认 `(require :name)` 的关键字/符号头，向量形 `(require [pkg/base])` 的依赖不进 `declared_closure`，缺依赖可能不在构建期被拒 | `langs/cli/src/bundle.rs` 的 `module_names` 只取 `items[1]` 的 Keyword/Symbol；向量形走 `_ => continue` | 扫描必须覆盖向量形 require（含 `:as`/`:refer`/`:rename` 选项），缺依赖在构建期具名拒绝；补合同 | CLI 打包 |
| **R2** | **应用面不装配锁图**：`--app` 路径只构造模块根，不装载 `zio.lock` 的包图，`foreign_require` 未在 app 上下文装配，因此首版验收工程（cli-tool）无法用真实项目验证锁的负例 | `langs/cli/src/main.rs` 的 `app_context` 只传 `ModuleRoots`，与 `language_parts` 的锁图装配路径不同 | app 模式必须装配同一锁图与外语 require 授权面；cli-tool 用**同一真实项目**验证缺锁、缺依赖、篡改摘要三类拒绝，并补无源码、无原缓存的异机正例 | CLI 应用面 |
| **R3** | **C SDK 未入发行**：C 嵌入 SDK 只能在本地 `tools/package.sh c-embed` 打包，核心发行没有附带它，外部宿主拿不到可下载的 SDK 与头文件 | `.github/workflows/release.yml` 只装配语言归档 | SDK 必须随核心 `v<version>` 发行附带为独立目标归档（不新增标签族、不改 ABI 名称），并与首版兼容烟测同批验证 | 发行 |
| **R4** | **WASI 制品依赖 checkout**：`zio build --target wasm-wasi` 通过在仓库根执行 `cargo build -p zio-wasi` 生成制品，安装后的发行树没有 checkout 就无法产出 WASI 制品 | `langs/cli/src/bundle.rs` 的 `write_wasi_app` 依赖 `current_exe` 反推仓库根并调用 cargo | 宣称 WASI 前必须解决：产出不依赖 checkout（预构建 runtime 或发行内置）；否则不得宣称 WASI 可独立分发 | CLI 打包 + 发行 |
| **R5** | **通用方法体内 `perform` 不能挂起**：GF 分派进入方法体后无法挂起，组合 `IOStream` 的 ZOS 方法仍走同步路径 | M1 第三轮历史记录（[current.md](current.md#m1-第三轮推进2026-12-12ioffi-地基与退出钩子)） | 必达文件 IO 范围内：补足挂起合同，或在 IO 可用性门中明确标注哪些流操作**不支持**在通用方法内挂起（不得静默） | VM 调度 |
| **R6** | **其余文件操作仍同步**：`FSOpen` 已接异步磁盘队列，其余文件操作（读写、stat、rename、目录）仍走同步通道 | 同上 | 必达：IO 可用性门按操作逐项标注同步/异步与取消语义；不得静默 | 宿主 IO |
| **R7** | **验收工程跑的是 debug 装配**：`acceptance_projects` 用 `tools/package.sh` 默认 profile（debug）打包，验收证据不等于 release 制品 | `tools/package.sh` 的 `PROFILE` 默认 `debug`；`langs/cli/tests/acceptance_projects.rs` 不传 `--profile` | 验收工程至少跑一次 release 装配；debug 与 release 的差异在记录中写明 | 验收 |

## 7. 并发与调度分层演进线（ADR-092 · 已采纳方向）

> 状态口径同 [ADR-092](../design/adrs.org#adr-092)：架构方向已采纳；标准库编程主面优先级（Task/Channel vs Actor）、便携任务字面量糖（如 `fn^`）及 L3 发行形态留待实施前细化。

| 阶段 | 对应里程碑 | 核心交付与前置 | 验收抓手（正反例与平台） |
| --- | --- | --- | --- |
| **Phase 1：L0 纤程完善** | M1 尾段 | Reduction 时间片软抢占（独立于 ADR-064 硬 fuel）、Reactor 事件循环融合（ADR-091 非阻塞网络 + 最小专用磁盘 IO 卸载 + Timer + Waker，原 VM 线程 `ParkEffect`/等待表独占交接所有权）、`TaskScope` + `Extent` 级联取消与监督隔离 | 死循环纤程不饿死同线程 IO/其他纤程；取消经 `discard` 释放全部独占句柄且每句柄仅关一次；迟到 `FSOpen` 关闭原生 `fd`；Native 全量 + WASM/WASI 按 Profile |
| **Phase 2：L1 多核多线程** | M2 前段 | Share-Nothing 多 VM 线程池（每核 1 VM）、`local_fibers` + `spawn_deque` 未启动任务窃取、通用 Blocking/FFI 卸载池、三级 `Transferable` 有效性协议与 `transfer!` | 多核计算吞吐扩展；活动 Fiber 线程亲和；嵌套可变对象的不可变向量拒入 Tier A；`transfer!` 活别名/切片/借用失败保原所有权、成功置 `:detached`；仅 Native |
| **Phase 3：L2 多进程隔离** | M2 中段 | `ProcessPoolSupervisor` 按能力 Profile 预热池、UDS/Pipe 控制面 + Shm RingBuffer 数据面、逻辑取消宽限期 + `SIGKILL` 硬取消 | 不可抢占原生/FFI 死循环或崩溃被硬隔离回收，主控进程与同池其他任务无损；Shm 往返零损坏；子进程越权被 OS 与能力集拒绝；仅 Native |
| **Phase 4：L3 分布式调度** | M2 后段 | **前置**：最小 `Assembly` + `.zioge`/`.zioc` 摘要与消息契约冻结。交付 `zio/cluster` 效应协议、内容寻址代码分发、Pull-Based Lease DAG 与 `ActorRef` Credit 流控、`SimClusterAssembly` 确定性仿真器 | 固定种子确定性复现丢包/乱序/租约重试；摘要不匹配拒绝执行；相对 TTL 传播与权限衰减合同全绿；单线程仿真跨 Native/WASM，集群传输限 Native |

## 8. 类型系统分阶段演进线（ADR-093）

| 阶段 | 对应里程碑 | 核心交付 | 验收抓手 |
| --- | --- | --- | --- |
| **Stage 1：L1 一等类型与协议** | M1 尾段 | 一等 `Type` 代数（`Or`/`?`/`And`/`OneOf`/`Vector`/`MapShape`/`Fn`/`Where`）、`deftype`、`defprotocol`/`extend-protocol`/`satisfies?`、`type?`/`check-type`、`the` 断言、`defclass :type` 写入校验 | 零 Reader 改动与核心 18 特殊形式不变；`satisfies?` 与 `is-a` 分离；槽写入类型不符抛 `type-error` |
| **Stage 2：L2 渐进静态分析器** | M2 | 模块头 `typecheck`/`safety` 开关（`R-MOD-13`）；顶层与函数/`let`/`let*`/`loop` 块首统一 `declare`（Lisp-2 `#'` + 解构/遮蔽/`recur` 时序与 `set!` 窄化失效）；Occurrence Typing 谓词窄化；可判定 `:effects` 闭环；绑定纪元的传递不可变容器 O(1) 证人缓存；LSP 集成 | 外层同名/`let*` 顺序同名/缺项默认求值 1 次/`recur` 失败不覆盖/`set!` 窄化失效合同全绿；`:effects ()` 开放调用拒绝、深处理正例、浅处理二次外泄拒绝、子句转发拒绝；可变槽与类/协议变更后证人失效拒收 |
| **Stage 3：L3 编译器类型特化** | M3–M4 | VM 局部数值拆箱（严格保持 `R-NUM-03` 溢出类型化错误等价，绝不擅自改语义升格 `BigInt`）、消费 ADR-089 完整分派失效合同的槽偏移直读与单态去虚化 → M4 原生后端（C/QBE/WASM）无装箱紧凑代码生成 | 优化开关两侧相同输入的值、类型与溢出条件 100% 等价（覆盖 `+`/`-`/`*`/取负/`recur`/跨 FFI）；方法/组合/类变更后去虚化立即失效且在途调用保旧版本；release 基准显著提速 |

## 9. 最终独立自举（M4 的形态）

- **可维护的引导链**。从发布的源码和可从源码重建的引导种子开始，文档记录种子的来源、版本、摘要和重建步骤。更换编译器或运行时后仍能重走这条链。
- **无 Rust 构建与运行**。在无 `rustc`、`cargo`、Rust 构建依赖及旧 Rust 版 Zio 的干净环境，用引导种子构建编译器、运行时和发行所需工具。新版产物继续从源码重建下一代，达到规范化固定点并通过语言合同。正式运行时与嵌入产物的依赖闭包也须验证无 Rust 组件。
- **跨实现合同**。首发核心合同和宿主互操作验收可同时用于当前 Rust 实现与未来 Zio 实现。宿主授权、值交换和制品兼容由版本化协议定义，Rust 内部类型和布局只属于当前实现。

## 10. 阶段依赖要点

- 内核优先。M1 仅推进通用标准库、宿主机制和核心验收所需消费者；应用与生态功能在 M2 按 ADR-087 Phase 6 推进。
- 每个语言特性以字节码 VM 为唯一语义权威面；Stage-0 AST 求值器只维护自举前端所需最小子集（ADR-087 铁律 1）。
- 行为改动合同先行（红 → 绿），验收纪律见 [AGENTS.md](../../AGENTS.md)。
- 性能结论一律引用 [基准方案](benchmarks.md) 的口径；没有基线不承诺倍率。
- paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530` 当前会话无连接器，本次路线图未同步。

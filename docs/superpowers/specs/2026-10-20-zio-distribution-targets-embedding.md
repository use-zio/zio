# Zio 发行、产物、嵌入与目标平台合同

状态：**方向已采纳，2026-10-20**。本合同记录用户确认的发行与演进边界，不表示新包已发布、新后端或新平台已实现。任务状态与排期以 paca 为准；能力证据以[特性矩阵](../../feature-matrix.md)为准。

本合同补充[语言与工具链规格](2026-10-11-zio-language-toolchain-design.md)及[外部引擎适配合同](2026-10-19-zio-foreign-engine-adapter.md)，不重启已验收工作包，也不迁移本轮 registry、构建脚本或现有制品名称。[架构](../../zio-architecture.md)、[发行](../../release.md)、[路线图](../../roadmap.md)与[任务镜像](../../zio-task-list.md)同步采用本方向。

## 1. 语言与自举

Zio 是语义独立的通用 Lisp。Rust 承担引导实现、VM、值/内存和可信宿主；Zio 承担逐步自托管的 reader、eval/apply、展开、分析和编译前端。已有 `zio self-build --verify` 的 Stage 1/2/3 固定点是第一阶段便携编译器证据，不是 Rust-free 声明。

自举不要求删除所有 Rust，不要求在 MCU 上编译编译器，也不等于机器码 AOT。开发机自举与交叉构建、设备端执行分别验收；硬件目标不需要携带编译器、LSP、MCP 或文档才能运行应用。

## 2. 少包发行与版本

| 入口 | 已采纳目标 | 当前事实 |
|---|---|---|
| Rust | 一个公共集成/引导包，名称待选择和核验；提供直接嵌入和必要引导能力 | 当前发行仍为六个 crates；本轮不改 crates.io |
| npm CLI | `@zio-lang/zio-cli`，安装同版本完整开发发行 | 当前为 `@lszio/zio`；新名称未迁移、未发布 |
| npm 引擎 | `@zio-lang/zio-core`，提供 JS/WASM 集成入口与明确的运行时 profile | 当前为 `@lszio/zio-core`；新名称未迁移、未发布 |
| GitHub Releases | 完整开发发行及独立 WASM 子集、校验和、许可证与清单 | 0.2.2 alpha 已发布 Linux x86_64/aarch64 开发归档与独立浏览器引擎 |

Rust 的“一个包”不是重新导出不可获取的私有 path crates 的 facade：发布包及其依赖必须在干净消费者环境中独立解析、构建、嵌入，不依赖仓库检出。内部 workspace crates 不必合并；公共边界与内部组织分开。实现时选择实际可发布的依赖/源码组织，不能用假入口掩盖多包依赖。

所有渠道与同次发行的 CLI、引擎、工具/资源采用同一版本，来自同一 tag，制品格式兼容性另行声明。平台 SDK 按目标/profile 按需取得，不为 OS、CPU、board 或每个后端增加独立公开包。JS/Python 模块产物不是新增官方 registry 包名。

公共 WASM 文件目标名为 **`zio_core.wasm`**。当前 wasm-bindgen 仍生成 **`zio_core_bg.wasm`** 及配套 glue；本轮不改名、不伪造兼容文件、不声称迁移已发生。后续迁移必须一起更新 glue、加载器、清单、下载与文档。

完整开发发行的统一入口目标为 `zio compile`、`zio build`、`zio image`、`zio self-build`、`zio fmt`、`zio lsp`、`zio mcp`。前六类当前已有入口；MCP 当前是独立 **`zio-mcp`** 二进制，标准 `initialize`、`notifications/initialized`、`tools/list`、`tools/call` 生命周期已在源码实现。统一 `zio mcp` 及完整发行闭包仍待实现/验收，不把新命令写成当前安装步骤。

## 3. 产物不是同一件事

| 产物 | 内容与宿主 | 当前边界 |
|---|---|---|
| `.zioc` | 便携编译模块，交给兼容 Zio runtime 加载 | 已有；不是机器码或完整运行时镜像 |
| `.zio-image` | 静态运行时对象图、环境与代码绑定 | 已有；不是活动执行栈或 OS 进程快照 |
| native application | runtime + source/bytecode/image payload | 已有实验性导出；**不是机器码 AOT** |
| browser application | 浏览器 WASM、JS glue 与应用 payload | 已有导出；资源闭包、真实浏览器与能力单独验收 |
| WASI application | WASI runtime 与应用 payload | 已有实验性导出；不等于浏览器 WASM |
| embedded library | Rust/JS 宿主进程直接装配 Zio 引擎 | 现有 API 是起点；统一公共合同待交付 |
| firmware | 目标 runtime + 预编译逻辑 + board/驱动集成 | ESP32/MCU 方向，尚未验证可行性 |
| JS/Python host module | 宿主可 import 的模块，包装 Zio runtime/编译制品 | 规划；优先模块包装，不冒充纯外语源码 |
| true transpilation | Zio 源码转换成目标语言源码 | 独立规划后端，不由 host module 包装实现 |

最小应用只保留实际使用的运行机制、库与引擎，但动态 eval、模块和外语调用若在依赖闭包内就不能随意裁掉。镜像保留身份、共享、循环、闭包；外部资源必须显式重建或拒绝保存，恢复后重新授予能力，不能恢复旧进程权限。

## 4. 三个互操作方向

1. **出站 FFI / 外部引擎**：Zio 调 Rust/JS/Python/Go。沿用[外部引擎合同](2026-10-19-zio-foreign-engine-adapter.md)的值、句柄、错误、profile 与显式授权；`inline`/读取宏是外语源码入口，不隐含 eval，也不是当前通用能力。
2. **入站 embedding**：Rust/JS 应用直接调用 Zio，无需 CLI/MCP 子进程。复用 `language_context` / `eval_source` 与 WASM `ZioSession`，不平行创建另一套 evaluator。
3. **真正转译**：Zio 到 JS/Python 等源码后端。必须另定语义子集、动态 eval、宏、condition、数值精度、源码位置和运行时依赖；未支持项显式拒绝。不因为宿主能 import 包装模块就宣称已转译或不需要 Zio runtime。

Rust/JS 嵌入的统一合同仍为规划：持久/隔离上下文、parse/compile/load/eval/call、显式宿主绑定、结构化值/错误/span、输出、预算/取消，以及句柄 owner、线程归属、释放/关闭、回调失效和能力矩阵。当前 Rust `Value` 为 `!Send`；不得把跨实例身份或跨线程共享当作默认承诺。Browser/Node/QuickJS 的 DOM、文件、网络、模块解析权限分别声明，不把一个 profile 的可用性当作另一个的证据。

JS/Python 模块先包装兼容版本的 Zio runtime 与编译制品，真实验收 `import` 后调用、值/错误传递与资源关闭。Python 从 Zio 调用的 sidecar 适配器与 Python 导入 Zio 模块方向相反，不能互相代替。

## 5. 目标矩阵与发布门槛

每个支持声明至少绑定 **OS + CPU + ABI/toolchain + runtime profile + board（设备适用时）**，附带能力、构建/安装/运行证据。能运行语言、能装完整开发工具、具备安全隔离是三种不同验收。

| OS/环境 | CPU | ABI/toolchain / profile | board | 状态 |
|---|---|---|---|---|
| Linux | x86_64 | GNU / native development + runtime | 不适用 | 0.2.2 alpha 已发行 |
| Linux | aarch64 | GNU / native development + runtime | 具体边缘设备另验 | 0.2.2 alpha 已发行；不代表所有 ARM 板 |
| Windows | x86_64、ARM64 | MSVC 等具体 ABI 待各目标核验 / native | 不适用 | 规划 |
| macOS | x86_64、ARM64 | Apple Darwin / native | 不适用 | 规划 |
| Linux/edge | ARM32 | 具体 ISA、hard/soft float、ABI 与 SDK 待定 | 按真实需求选定 | 规划；不混同 aarch64 |
| Browser | wasm32 | wasm-bindgen / browser page 或 Worker | 不适用 | 已有引擎；profile 能力不同 |
| WASI | wasm32 | WASI ABI/runtime 按产物声明 | 不适用 | 已有实验性产物；独立验收 |
| ESP32 family | Xtensa 或 RISC-V | 精确芯片、SDK、std/no_std profile 待测 | 必须选定 | 规划/可行性未证明 |
| 其他 MCU（如 Cortex-M） | ARM | 具体 ABI、SDK、runtime 待定 | 必须选定 | 按需独立规划，不借用 ESP32 证据 |

ESP32 **不是 ARM 的别名**。带 OS 的 ARM Linux 网关与裸机/RTOS MCU 分开；桌面完整运行时不能因 Rust 能交叉编译就宣称适配 MCU。`std`（如 SDK/RTOS）与 `no_std` 两条可行性均未证明，不能默认现有堆、对象系统、引擎和宿主可直接搬过去。

当前 alpha 不要求完成所有目标。新平台实现留在 Backlog，缺少真实环境证据不能标支持；Windows/macOS 不得用空隔离实现掩盖不支持能力。

## 6. ESP32/MCU 的最小真实闭环

先在开发机交叉构建 runtime + **预编译逻辑**，生成 ELF、可烧录镜像、分区/版本及校验信息，在选定芯片/实板以 GPIO 或传感器证明真实输入输出。后续再测 reader/宏/动态 eval 的内存与时延，不能直接承诺设备端完整交互环境。

必须记录 Flash、RAM、堆、栈、步数/执行时间、句柄与输出预算、重复执行后的内存稳态；明确看门狗、超预算安全态、设备权限、驱动边界、固件更新校验、断电恢复/回滚。中断、硬实时 ISR 与时序敏感驱动留在原生层；不声明 Zio 硬实时，不把平均执行时延当最坏情况保证。

## 7. 本轮在线探索与执行 profile

站点提供[可视化路线图](/roadmap/)与现有/部分/规划特性入口；Zio 文档示例可送入可编辑面板，显式执行真实浏览器 WASM，显示输出或错误。它不执行规划中的 CLI、外语读取宏、固件或新后端；不支持的例子保留说明，不伪造结果。

文档执行使用专用 module Worker 保持页面响应；停止或超时终止 Worker 并丢弃会话状态，重置不是回滚宿主副作用。它没有直接的页面 DOM、原生文件系统、进程、设备或模型宿主；**不是安全沙箱**：当前引擎含 `js/eval` 与 Worker globals，JS 互操作可能访问网络等 Worker API，只运行可信代码。已有完整 Playground 是单独的 DOM-capable 页面；DOM 示例转往该入口，不暗中在文档页面执行。

当前文档执行 profile 的应用层上限：源码 **64 KiB**、可见输出 **16 Ki 字符**，
单次运行可选 **1 / 2 / 5 秒**，首次引擎加载 **15 秒**。普通执行在同一 Worker
保留定义；停止、超时或重置丢弃会话。错误可能留下部分执行副作用，不能宣传成事务回滚；
输出截断/墙钟终止也不构成 VM 堆限额或宿主能力隔离。以上是本轮实现合同，尚非实跑验收记录。

本节描述本轮交付合同，不新增后端支持或浏览器外能力；实跑记录由 ZIO-034 验收维护，不能以文档文字代替真实浏览器验证。

## 8. Paca 归属与依赖

以下是任务标题中的逻辑编号，不是 paca 自动分配的 `#number`：

| 任务 | 前置 | 交付边界 |
|---|---|---|
| ZIO-016 | ZIO-001、015 | 少包/同版本完整开发发行、统一 CLI 与干净安装；仍待实现/验收 |
| ZIO-017 | ZIO-016 | 按声明矩阵验收多产物与发行，不要求先支持所有未来平台 |
| ZIO-030（P1 / M4） | ZIO-026；预算/生命周期依赖 ZIO-008/010 | Rust/JS 直接嵌入与统一 runtime API |
| ZIO-031（P2 / M4） | ZIO-030、017、020 | JS/Python host module；独立定义真正转译边界 |
| ZIO-032（P1 / M4） | ZIO-016/017、030 | Windows/macOS/ARM/edge Linux 的独立目标验收 |
| ZIO-033（P2 / IoT） | ZIO-026、010/011、030、032 的宿主解耦 | 选板、资源测量与安全更新的 MCU 固件闭环 |
| ZIO-034（P1 / docs / site） | 本轮已采纳方向；现有 Astro/WASM | 文档同步、路线图与真实在线执行探索；不实施 registry/平台迁移 |

截至采纳时，ZIO-030～033 与既有 ZIO-016/017 保持 Backlog，ZIO-034 为 In Progress。这里仅记录采纳时快照；后续状态只在 paca 更新，不在本地维护并行勾选表。

# M2–M4 阶段切分与前置证据

本文件只把[路线图](roadmap.md) §3、§5、§7–§9、§11–§12 的目标拆成可验收切片，并对照[当前里程碑](current.md) §3.4、§4–§6、§8、§11 与 ADR-089／092／093／099／100–116。**本文件不新增语言语义、不修改任何 ADR、不改变任何已记录状态，也不宣称任何能力已经实现。**

当前事实（[current.md §3.4](current.md#34-当前进度与任务列表2026-12-15-重标)）：M1 必达发行链尚未闭环，M2/M3/M4 均未开始。**M2 及以上目标不是 M1（v0.1.0）首发证据，不得用于填补、替代或提前宣称 M1 退出条件**；M1 口径仍以[路线图 §3–§4](roadmap.md#3-阶段依赖与退出)与[current.md §2](current.md#2-m1-退出条件与必达链)为准。

## 判定纪律

1. 每项能力须有**独立合同**（正例、反例、边界与失败形态）和**真实目标运行证据**：记录修订、目标、命令、退出码、结果摘要与未测范围。源码存在、模拟合同、设计决议或 Linux 上的成功都不能代替另一个目标的实跑证据（[platforms.md](platforms.md) 证据要求）。
2. 只有两项同时满足才可标记「完成」；未满足前一律记为「未开始／进行中／待验收」，不得在文档、站点或发行说明中写成已支持（[README.md](README.md) 三轴状态口径、[roadmap.md §5.3](roadmap.md#5-能力分层清单与证据要求)）。
3. 阶段门按顺序通过：前一阶段退出门未绿，不进入下一阶段实施；阶段内可并行取证（[roadmap.md §3](roadmap.md#3-阶段依赖与退出)）。
4. ADR 已采纳方向不等于交付；[ADR-100](../design/adrs.org#adr-100) 至 [ADR-116](../design/adrs.org#adr-116) 目前均为**提议**，涉及路径、协议或 API 切换的切片须先经相应 ADR 裁决（[current.md §7.2](current.md#72-待决提案需-adr尚未决定) P5–P8），不得以本计划代替决定。

## 阶段门

| 阶段 | 版本 | 前置（须先绿） | 退出门 | 平台范围 | 当前状态 |
| --- | --- | --- | --- | --- | --- |
| M2 | v1.0 | M1 全绿，且保存有可复跑的已发行样本（真实项目、锁、制品、SDK 消费者与失败样本） | 兼容回归、完整 AMOP 与 `Assembly`、ADR-092 L1/L2、ADR-093 Stage 2、ADR-090 外部工具链验收通过 | 具名 Native 目标逐项验证；分布式传输、图形宿主与新增平台独立取证 | 未开始 |
| M3 | v1.5 | M2 门禁全绿 | 除最小 VM Runtime 外工具链 100% Zio；优化开关两侧对 `+`/`-`/`*`/取负/`recur`/FFI 整数范围的值、类型与溢出条件 100% 等价；Runtime Micro-ABI 冻结签章 | Native x86_64/ARM64 + WASM | 未开始 |
| M4 | v2.0 | M3 等价性合同与 Micro-ABI 冻结 | 无 `rustc`/`cargo` 的干净环境从引导种子构建编译器、运行时与发行工具，并达到规范化固定点；全量语言/数值/并发/安全合同绿 | Linux/macOS/Windows Native（x86_64/ARM64）+ WASI/Browser WASM | 未开始 |

## M2（v1.0）

| 切片 | 前置 | 所需合同 | 真实目标运行证据 | 非目标 / 现状 |
| --- | --- | --- | --- | --- |
| 兼容范围与回归（[roadmap.md §3.2](roadmap.md#32-从-010-到-10)） | M1 全绿；保存已发行样本：真实项目、锁、制品、SDK 消费者与失败样本 | 逐项列出稳定语义、标准库 API、模块身份、锁格式、诊断、ABI 与目标平台；区分可直接使用、需重建、明确拒绝；同 Edition 原项目按原锁重建后值、错误与授权不漂移；旧镜像拒绝有原因和重建路径；破坏稳定语义走 Edition 决定（ADR-095） | 在具名 Native 目标上，用同一批已发行样本重建、升级、诊断、恢复与退出；同批合同复核替换后的实现 | 不是 M1 首发验收；未开始 |
| ADR-089 完整 AMOP 与 `Assembly`（[ADR-089](../design/adrs.org#adr-089)，[roadmap.md §3.2](roadmap.md#32-从-010-到-10)） | M1 基础 AMOP；兼容范围基线 | 五大协议族与快路径守门：基础/层内方法增删、组合替换、类重定义均原子失效快路径、PIC 与去虚化站点，在途调用保持进入时快照；双轨局部装配：词法 `with-syntax` 与运行期 `deflayer`／`defmethod ... :in`／`with-layers`／`without-layers`／`defassembly`／`with-assembly`；`active-layers`、`explain-dispatch`；槽语法 `:init`／`:arg`／`:scope`／`:readonly`／`:required`／`:type`、初始化失败原子回滚与只读/类共享槽约束 | 合同与具名 Native 实跑：重定义后在途调用保旧版本，新调用立即失效并重派发；热身后增删方法、组合替换、类重定义立即失效去虚化；`Layer` 不局部篡改既有实例物理槽布局 | 不新增 Edition；核心实现与 13 项三面契约（含 JSON/ZBW2 持久化与预算/隔离）已在开发分支 Linux x86_64 实跑通过，待 M1 门禁闭环与多目标复验 |
| ADR-012 Stage 2 渐进静态检查器与窄口强契约（[ADR-012](../design/adrs.org#adr-012)，Issue **#94** 提议深化） | M1 ADR-012 Stage 1 合同；#94 声明语法先经 ADR 裁决 | 模块头 `typecheck`／`safety` 开关与 `:shallow`/`:deep`/`:optional` 三态边界策略（#94 提议）；顶层与块首统一 `declare`；Occurrence Typing 谓词窄化；可判定 `:effects` 闭环、按类排除与 `:one-shot` 线性校验；FFI 不可伪造能力令牌与静态续体屏障检查；LSP 集成 | 合同与真实目标实跑：外层同名、`let*` 顺序同名、缺项默认求值 1 次、`recur` 失败不覆盖、`set!` 窄化失效；`:effects ()` 开放调用拒绝、深处理正例、浅处理二次外泄拒绝；FFI 越界续体与未授权能力静态拒绝；LSP 在目标上集成运行 | 不成为全程序静态定理证明器；#94 新语法仍为提议；核心静态检查（Occurrence Typing 正/补集窄化、set! 失效、&shallow 二次外泄、&once 线性单次 resume、子句/&result 防逃逸、静态调用/返回检查、ZIO-E110 诊断/CLI 路由与绑定纪元的持久容器 O(1) 类型证人缓存）已在开发分支 Linux x86_64 实跑通过（declare_contract 24/24、type_algebra_contract 26/26、diagnostic_contract 2/2、CLI test_runner_contract ZIO-E110 绿），FFI 续体屏障待续 |
| AI-Native 诊断与符号工具链（Issue **#93** 阶段二，[ADR-023](../design/adrs.org#adr-023)/[ADR-024](../design/adrs.org#adr-024)） | M1 P3 随仓 Skill 与 `ZIO-E*` 码表（R-ERR-10） | `zio doc --sexpr <symbol\|module>` 低 Token 符号/契约直查；`--diag-format=sexpr` 机器可解析报错（含 `:code`/`:location`/`:hint`/`:doc-ref`）；多模块局部编译与增量诊断 | 合同与目标实跑：查询不触发模块执行/副作用；单模块失败不阻断其余合法模块产出诊断与编译结果 | 随仓 Skill（#93 阶段一）前置至 M1 P3；本切片未开始 |
| 发行记录与多制品目录层（Issue **#75**，[ADR-022](../design/adrs.org#adr-022)） | M1 必达链与 #74 `.zioge` 兼容门闭环 | `release record` 格式与构建命令，独立标识标准修订、发行版本、运行器 profile/ABI、Zioge 格式、元数据 schema 与各制品摘要；支持记录→运行器绑定查询与多发行切换 | 目标实跑：同一站点挂载两份真实发行记录并切换版本，校验不兼容运行器拒绝与旧会话钉定 | 不阻断 v0.1.0 单发行必达链；未开始 |
| ADR-092 L1 多核多线程（[ADR-092](../design/adrs.org#adr-092)） | M1 全绿；ADR-089 完整分派失效合同；L0 分派失效基础 | Share-Nothing 多 VM 线程池（每核 1 VM）；`local_fibers` 与 `spawn_deque` 窃取未启动 `TaskSpec`；通用 Blocking/FFI 卸载池；三级 `Transferable` 有效性协议（Tier A 脱堆不可变只读、Tier B `transfer!` 无活别名/切片/借用，成功置 `:detached`、失败原子保所有权、Tier C 纯数据递归校验深拷贝，不可传值拒传）；活动 Fiber 线程亲和；权限只减不增；`TraceContext` 透传 | 按[基准方案](benchmarks.md)口径记录多核计算吞吐扩展与尾延迟、内存、句柄；活动 Fiber 线程亲和；嵌套可变对象不可变向量拒入 Tier A；`transfer!` 活别名/切片/借用失败保原所有权、成功置 `:detached`；仅 Native | WASM 不宣称多核；未开始 |
| ADR-092 L2 多进程隔离（[ADR-092](../design/adrs.org#adr-092)） | L1 | `ProcessPoolSupervisor` 按能力 Profile 预热池；UDS/Pipe 控制面与 Shm RingBuffer 数据面分离；逻辑取消宽限期后 `SIGKILL` 硬取消；子进程权限不扩大、越权拒绝 | 不可抢占原生/FFI 死循环或崩溃被硬隔离回收，主控进程与同池其他任务无损；Shm 往返零损坏；子进程越权被 OS 与能力集拒绝；仅 Native | 不是分布式；未开始 |
| ADR-092 L3 分布式调度（[ADR-092](../design/adrs.org#adr-092)，[roadmap.md §7](roadmap.md)） | 最小 `Assembly`、制品摘要与消息合同冻结 | 基于 `.zioge`/`.zioc` 摘要的内容寻址分发（不传闭包）；无状态 DAG 的 Pull-Based Lease 调度；有状态服务的 `ActorRef` + 有界邮箱 + Credit-Based 流控；跨节点相对剩余 TTL；`ClusterError`；授权递减；`SimClusterAssembly` 确定性仿真 | 固定种子复现丢包、乱序、过期、重试与错摘要拒绝；TTL 与权限只减不增；仿真跨 Native/WASM，真实集群传输限 Native | **不阻断 M2/v1.0**，独立验证；编程主面与 L3 发行形态仍待实施前细化；ADR-112 仍为提议；未开始 |
| ADR-090 外部工具链收敛（[ADR-090](../design/adrs.org#adr-090)） | ADR-090 Reader 零执行已落地 | 完整编译输入内容寻址缓存（`tag`、参数头、展开器标识与版本、桥 ABI、工具链、标志、目标与传递输入摘要）并锁定进 `zio.lock`；缓存命中仍复核当前授权与产物哈希；运行期与 `.zioge`/WASI 离线执行；候选代码、宏与 MOP 无权启动外部编译器 | 真实目标上外部编译、缓存命中与输入变更失效、撤权/改权限后再命中仍拒绝、脱网运行制品；按上述完整输入与摘要核对 | 不新增 Reader 语法；未开始 |

## M3（v1.5）

| 切片 | 前置 | 所需合同 | 真实目标运行证据 | 非目标 / 现状 |
| --- | --- | --- | --- | --- |
| ADR-012 Stage 3 编译器类型特化、JIT 守卫与翻译等价验证（[ADR-012](../design/adrs.org#adr-012)，Issue **#94** Phase C & **#97** 轨道 A/B） | Stage 2 合同；ADR-011 完整分派失效合同 | VM/JIT 局部数值拆箱与 `:shallow`/`:deep` 入口单次守卫（`--strict-jit-contract` deopt 诊断），严格保持溢出类型化错误等价（`drift == 0`）；轨道 A：独立 CI/开发侧 JIT/优化 pass Translation Validation（覆盖 peephole、i64 溢出/f64 NaN/±0.0/越界 deopt）；轨道 B（实验）：`toolchain/` 侧 `:verify` 区间分析、统一 `Model` 规约（PBT + 静态验证复用）与可选外部 SMT 反例引擎（三态输出 Verified/Counterexample/Unknown，反例回流 `ZIO-E*` JSON 诊断） | 优化开关两侧相同输入的值、类型与溢出条件 100% 等价；Translation Validation 捕获人为注入的误编译并输出最小反例；方法/组合/类变更失效合同；严格零污染 `zio-core --no-default-features` | 轨道 B（外部 SMT）为可选工具链实验能力，不引入交互式 proof script；M4 原生后端留到 Micro-ABI 冻结后；未开始 |
| ADR-099 工具链自举（[ADR-099](../design/adrs.org#adr-099)，[current.md §11](current.md#11-自举归属工作包adr-099)） | M2 门禁全绿；S1–S6 各自直接前置；ADR-106 等涉及发行装配的提议先裁决 | 三条归属测试（可信边界 → 不可替代性 → 引导种子）逐项判定；同一职责只有一套权威实现；除最小 VM Runtime 外工具链以 Zio 表达；包管理、格式化、测试运行器、编译器、文档、LSP、MCP 与发行工具按包重建；空缓存、无项目可启动，项目同名模块不能替换工具，工具授权不传入用户代码；种子记录来源、版本、摘要、重建步骤、首次使用者与退役条件；工具探针不削弱（[tooling-selfhost.md](tooling-selfhost.md) 发布规则）；数据库与集群不参与引导 | 各工具在目标上的等价合同与持续复跑：包管理/镜像/打包合同等价、格式化幂等与往返、query 合同等价、`zio-lsp`/`zio-mcp` 通过未削弱探针（`tools/lsp_probe.py`、`tools/mcp_live_test.mjs`）；M3 平台范围 Native x86_64/ARM64 + WASM | 当前既存状态（[current.md §11](current.md#11-自举归属工作包adr-099)）：S1/S2/S3/S6 部分，S4/S5/S7 未做；`zio-mcp` 在 harness seam 完成前仍是 Rust 引导产物；未开始验收 |
| Runtime Micro-ABI 冻结签章（[roadmap.md §3](roadmap.md#3-阶段依赖与退出)、[§5.1](roadmap.md#5-能力分层清单与证据要求)、[§9](roadmap.md)） | M2 全绿；Stage 3 优化等价合同；跨实现宿主协议边界明确（宿主授权、值交换、制品兼容；Rust 内部类型与布局不属于协议） | 可冻结的版本化运行时/宿主边界协议与跨实现合同；冻结后旧实现与新实现可交叉验证；首位使用者、来源、摘要、重建命令与退役条件有记录 | 冻结前的等价合同与冻结记录；冻结后在新旧实现上复跑同一批核心合同与宿主互操作验收 | 现行文档未规定签章形式、责任人与载体；需设计侧先明确，本文不代定；未开始 |

## M4（v2.0）

| 切片 | 前置 | 所需合同 | 真实目标运行证据 | 非目标 / 现状 |
| --- | --- | --- | --- | --- |
| ADR-093 Stage 3 M4 原生后端（[ADR-093](../design/adrs.org#adr-093)，[roadmap.md §5.1](roadmap.md#5-能力分层清单与证据要求)） | Stage 2；M3 优化等价合同；Runtime Micro-ABI 冻结 | C/QBE/WASM 原生后端无装箱紧凑代码生成；与 VM 同一语义权威面；优化开关两侧值、类型与溢出条件 100% 等价；完整分派失效合同继续生效；不改变精确数值与错误语义 | 在 M4 各目标上复跑值/类型/溢出等价、去虚化失效与在途调用保旧版本合同；按[基准方案](benchmarks.md)记录 release 基准 | 不在本里程碑前宣称原生后端；未开始 |
| 无 Rust 独立自举（[roadmap.md §3](roadmap.md#3-阶段依赖与退出)、[§9](roadmap.md)） | M3 等价性合同与 Micro-ABI 冻结；M4 引导链文档与种子 | 从发布的源码与可从源码重建的引导种子开始，记录种子来源、版本、摘要与重建步骤；无 `rustc`/`cargo`/Rust 构建依赖及旧 Rust 版 Zio 的干净环境，用引导种子构建编译器、运行时与发行所需工具；新版产物继续从源码重建下一代并达到规范化固定点；跨实现核心合同与宿主互操作验收可同时用于当前 Rust 实现与未来 Zio 实现；正式运行时与嵌入产物依赖闭包无 Rust 组件；A 档可信内核按三条测试保留，不为 Rust 行数归零而重写（ADR-099） | 在 Linux/macOS/Windows Native（x86_64/ARM64）+ WASI/Browser WASM 各目标的干净无 Rust 环境中实跑：从引导种子构建 → 重建下一代 → 规范化固定点 → 全量语言/数值/并发/安全合同绿；逐目标记录修订、命令、退出码、摘要与未覆盖范围 | 不是 M1/M2/M3 的证据；ESP32 仍为仅编译可行性线，不是支持目标；活动续体跨节点迁移仍在现行合同之外；未开始 |

## 与 ADR-100–116 及工程批次的关系

[roadmap.md §11](roadmap.md#11-架构提议的实施顺序) 的 P0.1–P3 是建议工程顺序，不对应版本号：应用与生态自 M2 起推进、不进入引导依赖；P1.3、P2.3 分别衔接 M3 工具自举；P3 依赖 §7 L3 的制品与消息合同，先确定性仿真再跨节点。它们目前全部依赖**提议**中的 ADR-100–116 与 current.md §7.2 P5–P8 的裁决，只有在决定采纳、合同建立并取得目标级证据后，才可并入对应阶段或作为独立验收项；不得据此提前宣称 M2/M3/M4 达成。[ADR-094](../design/adrs.org#adr-094) 的原生包装运行时装载（A6）仍是提议，未纳入上述任何退出门（[current.md §6](current.md#6-adr-094-采纳承诺不得静默取消)）。

# Zio 总路线图

本文件是 `docs/plan/` 唯一的路线图活文档。此前的并行计划（architecture-reset、v0.8-program、foundation-program、implementation-baseline、work-packages、v1-core-freeze-program）已收敛：现行裁决以 [ADR-087](../design/adrs.org#adr-087)（全文 [drafts/adr-087-v1-core-freeze.org](../design/drafts/adr-087-v1-core-freeze.org)）、效应内核修订 [ADR-088](../design/adrs.org#adr-088)（全文 [drafts/adr-088-effect-kernel-v2.org](../design/drafts/adr-088-effect-kernel-v2.org)）、ZOS/AMOP 与双轨装配 [ADR-089](../design/adrs.org#adr-089)、外语块与工具链收敛 [ADR-090](../design/adrs.org#adr-090)、Effect-First IO [ADR-091](../design/adrs.org#adr-091)、四级分层调度 [ADR-092](../design/adrs.org#adr-092)（全文 [drafts/adr-092-tiered-scheduling.org](../design/drafts/adr-092-tiered-scheduling.org)）以及 Lisp 原生渐进类型系统 [ADR-093](../design/adrs.org#adr-093)（全文 [drafts/adr-093-lisp-native-type-system.org](../design/drafts/adr-093-lisp-native-type-system.org)）为准，旧计划全文保存在 git 历史（`5f84d33` 及之前的提交，`git show` 可查）。

当前执行状态与任务台账见 [current.md](current.md)，生成计数见 [status.md](status.md)，行为证据见 [feature-matrix.md](feature-matrix.md)。

## 版本轴

```
v0.1.0 干净首发 → v1.0 全栈生态 → v1.5 自举前置（去 Rust 重依赖）→ v2.0 完全自举（零 Rust）
```

首版版本号定为 `v0.1.0`：`0.2–0.7.5` 探索期的历史提交与旧 Release/Tag 在 M1 收尾时本地 `git bundle` 冷备份并经二次确认后清理/压缩，以干净的章程、工程框架与首版语法作为 `v0.1.0` 正式起点。

## 里程碑

| 里程碑 | 核心定位 | 关键交付与内部前置 | 退出门禁（含前置、正反例与适用平台） |
| --- | --- | --- | --- |
| **M0：瘦身、章程与首版语法** | 定清节奏、章程、工具链与预期语法 | 1. 语法先行：梳理 v0.1 预期语法与核心特性，落地 `docs/book/`（语言线）<br>2. 工程瘦身：合入 `feat/zio-v0.1-s1-s2` 干净基线；清理临时目录、过时脚本、`docs/plan/history/`；`contribs/tensor`、`contribs/python` 解耦出默认门禁<br>3. `justfile` 分层入口 + 单份整合报告（`target/reports/latest.{md,json}`）+ CI 对齐 | **前置**：S1/S2 合入；**门禁**：首版语法文档定稿；`just check` < 2 min；`just verify <profile>` 产出单份 MD+JSON 整合报告；**平台**：Linux Native CI + WASM 构建 |
| **M1：v0.1.0 干净首发** | 单一 VM 执行面，干净首版发布 | 1. 按 ADR-087 / ADR-088 收尾：Phase 2 剩余（含一等处理器、四级效应引擎与 `Extent` 双轴四格）+ `/` 路径声明式模块（含 `typecheck`/`safety` 头）+ 包锁/FFI + 3 谓词/18 特殊形式<br>2. 落地 ADR-089 精简槽与基础 AMOP（`set-slot!`、`:init` 惰性跳过、`:scope :class` 回滚与五态）、ADR-090 外语块 Reader、ADR-091 Effect-First IO、ADR-092 **L0 纤程软抢占 + Reactor 融合**（含 M1 最小异步宿主后端：Native 走 `epoll`/`kqueue` 非阻塞网络 + 最小专用磁盘 IO 卸载线程，经原 VM 线程 `ParkEffect`/等待表交接所有权；WASI/Browser 按平台 Profile fail-closed 或走对应异步桥）与 ADR-093 **Stage 1 一等类型/协议/`the`**<br>3. 语言形态统一为 VM：退场 `interpreter.rs`，收缩 `eval.rs`；目录与模块规范落地<br>4. 历史净化：本地冷备份 → 二次确认 → 压缩 `main`、清理旧 Tag/Release、全仓版本 `0.1.0`、首发 | **前置**：M0 门禁全绿、ADR-088/089/090/091/093 语义冻结；**正反例门禁**：全仓单一 VM 语义、Stage 1/2/3 自举固定点与 M2 内存门；覆盖效应四级/浅处理/五入口屏障、槽五态与初始化回滚、异步 IO 注册失败/完成取消双向竞态/迟到 `FSOpen` 关闭、`:atomic` 提交前后取消、`defprotocol`/`satisfies?` 与非法槽写 `type-error`；**平台**：Linux/macOS/Windows Native（完整异步后端）+ WASI（受控 FS/禁用不支持外语块）+ Browser WASM（fail-closed FS） |
| **M2：v1.0 全栈生态** | 生产可用 + 旗舰应用验证 | 1. **先置底座**：补齐 ADR-089 完整 AMOP 与最小/完整 `Assembly`（词法 `with-syntax` + 动态 `Layer` 增量叠放与完整失效合同）、ADR-090 外部工具链收敛（完整编译输入缓存键 + 缓存命中授权复核），并冻结 L3 依赖的静态制品（`.zioge`/`.zioc`）摘要与线协议消息契约<br>2. 落地 ADR-092（**已采纳方向**，实施前细化编程主面与 L3 发行形态）：**L1 Share-Nothing 多核 VM 线程池**（未启动 `TaskSpec` 窃取 + 通用 Blocking/FFI 卸载池 + 传递验证 `Transferable`/`transfer!`）→ **L2 多进程隔离池**（预热 + Shm RingBuffer + 超时 `SIGKILL`）→ 以前置 `Assembly` 与静态制品/消息契约为输入落地 **L3 分布式计算协议库**（`zioge` 摘要分发、ActorRef/Credit 流控、Pull-Based DAG 与 `SimClusterAssembly` 确定性仿真）<br>3. 落地 ADR-093 **Stage 2 渐进静态检查器**（顶层与块首统一 `declare` + Occurrence Typing + 可判定 `:effects` 闭环 + 绑定纪元的不可变容器 O(1) 证人 + LSP 集成）<br>4. WASM 回调/SSE/WS、Postgres；`zio/datalog`·`db`·`ui`·`graph` 生态包；groiz/loom/server 统一版本；Notez 全栈落地 | **前置**：M1 `v0.1.0` 门禁全绿；L3 须先过最小 `Assembly` 与静态制品/消息契约门禁；**正反例门禁**：`v1.0.0` 发版；多核扩展、不可变向量嵌套可变对象拒入 Tier A、`transfer!` 活别名/失败保所有权、子进程原生死循环 `SIGKILL` 回收、仿真器固定种子复现丢包/乱序；`declare` 遮蔽/解构默认求值 1 次/`recur` 失败无半覆盖/`set!` 窄化失效、显式 `:effects ()` 四类正反例、类/协议变更后证人失效；Notez 桌面/Web 跑通；**平台**：Native（L1/L2/L3 全量）+ Browser WASM（L0 + 回调注册表/Promise 桥） |
| **M3：v1.5 自举前置** | 非内核全部 Zio 化 | 1. CLI/包管理/fmt/LSP/测试框架与 ADR-093 静态检查器全 Zio 化；剥离 `zio-core` 重运行时依赖<br>2. 启动 ADR-093 **Stage 3 VM 局部拆箱与槽直读特化**（严格保持 `R-NUM-03` 溢出类型化错误等价，消费 ADR-089 完整分派失效合同）<br>3. **冻结 Runtime Micro-ABI**（含堆/根、跨线程 Transfer、Reactor 宿主与特化等价性合同）作为 M4 后端输入 | **前置**：M2 `v1.0.0` 门禁全绿；**正反例门禁**：除最小 VM Runtime 外工具链 100% Zio；优化开关两侧对 `+`/`-`/`*`/取负/`recur`/FFI 整数范围的值、类型与溢出条件 100% 等价；热身后增删方法/组合替换/类重定义立即失效去虚化且在途调用保旧版本；Micro-ABI 冻结签章；**平台**：Native x86_64/ARM64 + WASM |
| **M4：v2.0 完全自举** | 脱离 Rust，独立语言 | 以 M3 特化等价性合同与冻结的 Runtime Micro-ABI 为输入：纯 Zio 后端代码生成（C/QBE/WASM 先行，消费 ADR-093 Stage 3 类型特化信息实现原生拆箱与紧凑布局）；纯 Zio 运行时与 GC；零 Rust 引导链与 Stage-N 固定点 | **前置**：M3 特化等价性合同全绿与 Micro-ABI 冻结；**正反例门禁**：无 `rustc`/`cargo` 构建机完成全量编译、Stage-N 固定点与全量语言/数值/并发/安全合同（含优化开关等价回归）；**平台**：Linux/macOS/Windows Native（x86_64/ARM64）+ WASI/Browser WASM |

## 并发与调度分层演进线（ADR-092 · 已采纳方向）

> 状态口径同 [ADR-092](../design/adrs.org#adr-092)：架构方向已采纳；标准库编程主面优先级（Task/Channel vs Actor）、便携任务字面量糖（如 `fn^`）及 L3 发行形态留待实施前细化。

| 阶段 | 对应里程碑 | 核心交付与前置 | 验收抓手（正反例与平台） |
| --- | --- | --- | --- |
| **Phase 1：L0 纤程完善** | M1 尾段 | Reduction 时间片软抢占（独立于 ADR-064 硬 fuel）、Reactor 事件循环融合（ADR-091 非阻塞网络 + M1 最小专用磁盘 IO 卸载 + Timer + Waker，原 VM 线程 `ParkEffect`/等待表独占交接所有权）、`TaskScope` + `Extent` 级联取消与监督隔离 | 死循环纤程不饿死同线程 IO/其他纤程；取消经 `discard` 释放全部独占句柄且每句柄仅关一次；迟到 `FSOpen` 关闭原生 `fd`；Native 全量 + WASM/WASI 按 Profile |
| **Phase 2：L1 多核多线程** | M2 前段 | Share-Nothing 多 VM 线程池（每核 1 VM）、`local_fibers` + `spawn_deque` 未启动任务窃取、通用 Blocking/FFI 卸载池、三级 `Transferable` 有效性协议与 `transfer!` | 多核计算吞吐扩展；活动 Fiber 线程亲和；嵌套可变对象的不可变向量拒入 Tier A；`transfer!` 活别名/切片/借用失败保原所有权、成功置 `:detached`；仅 Native 平台 |
| **Phase 3：L2 多进程隔离** | M2 中段 | `ProcessPoolSupervisor` 按能力 Profile 预热池、UDS/Pipe 控制面 + Shm RingBuffer 数据面、逻辑取消宽限期 + `SIGKILL` 硬取消 | 不可抢占原生/FFI 死循环或崩溃被硬隔离回收，主控进程与同池其他任务无损；Shm 往返零损坏；子进程越权被 OS 与能力集拒绝；仅 Native 平台 |
| **Phase 4：L3 分布式调度** | M2 后段 | **前置**：最小 `Assembly` + `.zioge`/`.zioc` 摘要与消息契约冻结。交付 `zio/cluster` 效应协议、内容寻址代码分发、Pull-Based Lease DAG 与 `ActorRef` Credit 流控、`SimClusterAssembly` 确定性仿真器 | 固定种子确定性复现丢包/乱序/租约重试；摘要不匹配拒绝执行；相对 TTL 传播与权限衰减合同全绿；单线程仿真跨 Native/WASM，集群传输限 Native |

## 类型系统分阶段演进线（ADR-093）

| 阶段 | 对应里程碑 | 核心交付 | 验收抓手 |
| --- | --- | --- | --- |
| **Stage 1：L1 一等类型与协议** | M1 尾段 | 一等 `Type` 代数（`Or`/`?`/`And`/`OneOf`/`Vector`/`MapShape`/`Fn`/`Where`）、`deftype`、`defprotocol`/`extend-protocol`/`satisfies?`、`type?`/`check-type`、`the` 断言、`defclass :type` 写入校验 | 零 Reader 改动与核心 18 特殊形式不变；`satisfies?` 与 `is-a` 分离；槽写入类型不符抛 `type-error` |
| **Stage 2：L2 渐进静态分析器** | M2 | 模块头 `typecheck`/`safety` 开关（`R-MOD-13`）；顶层与函数/`let`/`let*`/`loop` 块首统一 `declare`（Lisp-2 `#'` + 解构/遮蔽/`recur` 时序与 `set!` 窄化失效）；Occurrence Typing 谓词窄化；可判定 `:effects` 闭环（未写放行、闭合集守门开放调用并计入子句/`&result`/浅处理二次外泄）；绑定纪元的传递不可变容器 O(1) 证人缓存；LSP 集成 | 外层同名/`let*` 顺序同名/缺项默认求值 1 次/`recur` 失败不覆盖/`set!` 窄化失效合同全绿；`:effects ()` 开放调用拒绝、深处理正例、浅处理二次外泄拒绝、子句转发拒绝；可变槽与类/协议变更后证人失效拒收 |
| **Stage 3：L3 编译器类型特化** | M3–M4 | VM 局部数值拆箱（严格保持 `R-NUM-03` 溢出类型化错误等价，绝不擅自改语义升格 `BigInt`）、消费 ADR-089 完整分派失效合同的槽偏移直读与单态去虚化 → M4 原生后端（C/QBE/WASM）无装箱紧凑代码生成 | 优化开关两侧相同输入的值、类型与溢出条件 100% 等价（覆盖 `+`/`-`/`*`/取负/`recur`/跨 FFI）；方法/组合/类变更后去虚化立即失效且在途调用保旧版本；release 基准显著提速 |

## 阶段依赖要点

- 内核先于生态：M1 语义冻结前不动 `libs/` 领域库与 apps 重写（apps 统一重写在 M2 / ADR-087 Phase 6）。
- 每个语言特性以字节码 VM 为唯一语义权威面；Stage-0 AST 求值器只维护自举前端所需最小子集（ADR-087 铁律 1）。
- 行为改动合同先行（红 → 绿），验收纪律见 [AGENTS.md](../../AGENTS.md)。

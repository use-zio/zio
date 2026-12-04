# Zio 总路线图

本文件是 `docs/plan/` 唯一的路线图活文档。此前的并行计划（architecture-reset、v0.8-program、foundation-program、implementation-baseline、work-packages、v1-core-freeze-program）已收敛：现行裁决以 [ADR-087](../design/adrs.org#adr-087)（全文 [drafts/adr-087-v1-core-freeze.org](../design/drafts/adr-087-v1-core-freeze.org)）、效应内核修订 [ADR-088](../design/adrs.org#adr-088)（全文 [drafts/adr-088-effect-kernel-v2.org](../design/drafts/adr-088-effect-kernel-v2.org)）、ZOS/AMOP 与双轨装配 [ADR-089](../design/adrs.org#adr-089)、外语块与工具链收敛 [ADR-090](../design/adrs.org#adr-090)、Effect-First IO [ADR-091](../design/adrs.org#adr-091)、四级分层调度 [ADR-092](../design/adrs.org#adr-092)（全文 [drafts/adr-092-tiered-scheduling.org](../design/drafts/adr-092-tiered-scheduling.org)）以及 Lisp 原生渐进类型系统 [ADR-093](../design/adrs.org#adr-093)（全文 [drafts/adr-093-lisp-native-type-system.org](../design/drafts/adr-093-lisp-native-type-system.org)）为准，旧计划全文保存在 git 历史（`5f84d33` 及之前的提交，`git show` 可查）。

当前执行状态与任务台账见 [current.md](current.md)，生成计数见 [status.md](status.md)，行为证据见 [feature-matrix.md](feature-matrix.md)。

## 版本轴

```
v0.1.0 干净首发 → v1.0 全栈生态 → v1.5 自举前置（去 Rust 重依赖）→ v2.0 完全自举（零 Rust）
```

首版版本号定为 `v0.1.0`：`0.2–0.7.5` 探索期的历史提交与旧 Release/Tag 在 M1 收尾时本地 `git bundle` 冷备份并经二次确认后清理/压缩，以干净的章程、工程框架与首版语法作为 `v0.1.0` 正式起点。

## 里程碑

| 里程碑 | 核心定位 | 关键交付 | 退出门禁 |
| --- | --- | --- | --- |
| **M0：瘦身、章程与首版语法** | 定清节奏、章程、工具链与预期语法 | 1. 语法先行：梳理 v0.1 预期语法与核心特性，落地 `docs/book/`（语言线）<br>2. 工程瘦身：合入 `feat/zio-v0.1-s1-s2` 干净基线；清理临时目录、过时脚本、`docs/plan/history/`；`contribs/tensor`、`contribs/python` 解耦出默认门禁<br>3. `justfile` 分层入口 + 单份整合报告（`target/reports/latest.{md,json}`）+ CI 对齐 | 首版语法文档定稿；`just check` < 2 min；`just report` 产出单份 MD+JSON 整合报告 |
| **M1：v0.1.0 干净首发** | 单一 VM 执行面，干净首版发布 | 1. 按 ADR-087 / ADR-088 收尾：Phase 2 剩余（含一等处理器与四级效应引擎）+ `/` 路径声明式模块 + 包锁/FFI + 3 谓词/18 特殊形式<br>2. 落地 ADR-089 精简槽与基础 AMOP、ADR-090 外语块 Reader、ADR-091 Effect-First IO、ADR-092 **L0 纤程软抢占 + Reactor 融合** 与 ADR-093 **Stage 1 一等类型/协议/`the`**<br>3. 语言形态统一为 VM：退场 `interpreter.rs`，收缩 `eval.rs`；目录与模块规范落地<br>4. 历史净化：本地冷备份 → 二次确认 → 压缩 `main`、清理旧 Tag/Release、全仓版本 `0.1.0`、首发 | 全仓单一 VM 语义；历史与发布页干净；`v0.1.0` 全门禁报告全绿 |
| **M2：v1.0 全栈生态** | 生产可用 + 旗舰应用验证 | 1. 落地 ADR-092 **L1 Share-Nothing 多核 VM 线程池**（未启动任务窃取 + Blocking/FFI 卸载池 + `Transferable`/`transfer!`）与 **L2 多进程隔离池**（预热 + Shm RingBuffer + 超时 `SIGKILL`）<br>2. 落地 ADR-092 **L3 分布式计算协议库**（`zioge` 摘要分发、ActorRef/Credit 流控、Pull-Based DAG 与确定性仿真器 `SimClusterAssembly`）与 ADR-093 **Stage 2 渐进静态检查器**（统一 `declare` + Occurrence Typing + 可选 `:effects` + 不可变容器 O(1) 证人 + LSP 集成）<br>3. 补齐 ADR-089 完整 AMOP/`Assembly` 与 ADR-090 外部工具链收敛；WASM 回调/SSE/WS、Postgres；`zio/datalog`·`db`·`ui`·`graph` 生态包；groiz/loom/server 统一版本；Notez 全栈落地 | `v1.0.0` 正式发版；多核/进程隔离/仿真调度、渐进类型合同与 Notez 桌面/Web 真实场景跑通 |
| **M3：v1.5 自举前置** | 非内核全部 Zio 化 | CLI/包管理/fmt/LSP/测试框架与 ADR-093 静态检查器全 Zio 化；启动 ADR-093 **Stage 3 VM 局部拆箱与槽直读特化**；Runtime Micro-ABI（含跨线程 Transfer 与 Reactor 宿主契约）冻结；剥离 `zio-core` 重运行时依赖 | 除最小 VM Runtime 外工具链 100% Zio |
| **M4：v2.0 完全自举** | 脱离 Rust，独立语言 | 纯 Zio 后端代码生成（C/QBE/WASM 先行，消费 ADR-093 Stage 3 类型特化信息实现原生拆箱与紧凑布局）；纯 Zio 运行时与 GC；零 Rust 引导链与 Stage-N 固定点 | 构建机无 `rustc`/`cargo` 可完成全量编译与测试 |

## 并发与调度分层演进线（ADR-092）

| 阶段 | 对应里程碑 | 核心交付 | 验收抓手 |
| --- | --- | --- | --- |
| **Phase 1：L0 纤程完善** | M1 尾段 | Reduction 时间片软抢占（独立于 ADR-064 硬 fuel）、Reactor 事件循环融合（ADR-091 IO + Timer + Waker）、`TaskScope` + `Extent` 级联取消与监督隔离 | 死循环纤程不饿死同线程 IO/其他纤程；取消经 `discard` 释放全部独占句柄 |
| **Phase 2：L1 多核多线程** | M2 前段 | Share-Nothing 多 VM 线程池（每核 1 VM）、`local_fibers` + `spawn_deque` 未启动任务窃取、Blocking/FFI 卸载池、三级 `Transferable` 与 `transfer!` 所有权转移 | 多核计算吞吐扩展；活动 Fiber 线程亲和；`transfer!` 后原句柄 `:detached`；不可传值报 `NotTransferable` |
| **Phase 3：L2 多进程隔离** | M2 中段 | `ProcessPoolSupervisor` 按能力 Profile 预热池、UDS/Pipe 控制面 + Shm RingBuffer 数据面、逻辑取消宽限期 + `SIGKILL` 硬取消 | 不可抢占原生/FFI 死循环或崩溃被硬隔离回收，主控进程与同池其他任务无损 |
| **Phase 4：L3 分布式调度** | M2 后段 | `zio/cluster` 效应协议、基于 `.zioge`/`.zioc` 摘要的内容寻址代码分发、Pull-Based Lease DAG 与 `ActorRef` Credit 流控、`SimClusterAssembly` 确定性仿真器 | 固定种子确定性复现丢包/乱序/租约重试；相对 TTL 传播与权限衰减合同全绿 |

## 类型系统分阶段演进线（ADR-093）

| 阶段 | 对应里程碑 | 核心交付 | 验收抓手 |
| --- | --- | --- | --- |
| **Stage 1：L1 一等类型与协议** | M1 尾段 | 一等 `Type` 代数（`Or`/`?`/`And`/`OneOf`/`Vector`/`MapShape`/`Fn`/`Where`）、`deftype`、`defprotocol`/`extend-protocol`/`satisfies?`、`type?`/`check-type`、`the` 断言、`defclass :type` 写入校验 | 零 Reader 改动与核心 18 特殊形式不变；`satisfies?` 与 `is-a` 分离；槽写入类型不符抛 `type-error` |
| **Stage 2：L2 渐进静态分析器** | M2 | 模块头 `typecheck`/`safety` 开关；顶层与函数/`let`/`let*`/`loop` 块首统一 `declare`（Lisp-2 `#'` + 解构兼容）；Occurrence Typing 谓词窄化；可选 `:effects` 闭环核对（未写放行）；不可变容器 O(1) 类型证人缓存；LSP 集成 | 并行 `let` vs 顺序 `let*`、`loop` 与自由声明作用域合同全绿；大不可变容器跨边界校验摊还 O(1)；显式 `:effects ()` 拦截未处理 `perform` |
| **Stage 3：L3 编译器类型特化** | M3–M4 | VM 局部数值拆箱（溢出安全提升 `BigInt`）、结合 ADR-089 快路径位图的槽偏移直读与单态去虚化 → M4 原生后端（C/QBE/WASM）无装箱紧凑代码生成 | 数值精确塔溢出不回绕合同全绿；热循环拆箱与槽直读 release 基准显著提速 |

## 阶段依赖要点

- 内核先于生态：M1 语义冻结前不动 `libs/` 领域库与 apps 重写（apps 统一重写在 M2 / ADR-087 Phase 6）。
- 每个语言特性以字节码 VM 为唯一语义权威面；Stage-0 AST 求值器只维护自举前端所需最小子集（ADR-087 铁律 1）。
- 行为改动合同先行（红 → 绿），验收纪律见 [AGENTS.md](../../AGENTS.md)。

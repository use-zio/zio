# Zio 架构复位与工程化计划

- 日期：2026-11-26
- 状态：active
- 计划基线：0.7.3（用户口径）
- 实测 checkout：workspace 0.7.1（C13 版本同步前）
- 适用：0.7.3 起
- 读者：后续 agent、维护者
- 入口：本文件维护实施顺序与阶段门。历史规划保存在[历史材料](history/README.md)，当前验收记录见[实现基线](implementation-baseline.md)。

## 0. 先读什么

1. 本文件。
2. [语言地图](../design/language-map.org)、[系统架构](../design/zio-architecture.org)、[ADR](../design/adrs.org)、[包设计](../design/packages.org)。
3. 对应工作包引用的 design 文档。
4. 代码与合同测试。

不要从 [history](history/) 直接开工；不要把旧计划里的“当前”“已验证”当作今天的事实。本文把**已核实事实**、**目标**、**待决**和**阶段门**分开写。

本文件已经把“Zio 总体架构 0.3”的语言、运行时、Web、Explorer、Live 目标并进来，但保留 package-first 的工程基线。两者冲突时，以本文的冻结决策和阶段门为准，直到对应 ADR 正式修订。

## 1. 一句话

把 Zio 从“Rust 实现 + Zio 库 + 周边工具”复位为：

> **Zio package 是第一组织单位，Rust 是薄可信内核，target 是交付形态，FFI 是生态入口；语言、运行时、Web、Explorer 共享同一个 VM 和同一张包图。**

三条主线必须同时成立：

1. **工程化主线**：package、lock、target、registry、FFI、构建缓存、发布。
2. **语言/运行时主线**：CL 原生语义、Lisp-2、Multiple Values ABI、控制模型、ZOS、VM 权威。
3. **产品主线**：Zio Web、SSR、Renderer、Explorer、Debugger、Live、zioge。

产品主线不能反过来定义语言语义；工程化主线不能等到产品做完才补。

## 2. 实施前审计基线（2026-11-26）

本节记录 C13 前的原始观察。版本同步和后续实测见[实现基线](implementation-baseline.md)，标签及发布状态见[发行说明](release.md)。

### 2.1 版本事实

| 检查 | 结果 |
| --- | --- |
| 计划基线 | 0.7.3（用户 2026-11-26 口径） |
| 本 checkout 的 Cargo.toml | workspace.package = 0.7.1；五个 workspace.dependencies 也是 0.7.1 |
| 最新 git tag | v0.5.0 |
| npm 身份文件 | contribs/node/zio 与 zio-core 仍为 0.7.1 |
| build-info 断言 | apps/site/scripts/check-build-info.mjs 仍断言 0.7.1 |
| 结论 | 计划按 0.7.3 组织；代码/发布面同步列为 C13，Phase 0 第一项 |

**不要在没有 C13 的情况下对外宣称 0.7.3 已发布。** 版本事实、tag、CHANGELOG、npm 身份、build-info 必须一起对齐。

### 2.2 已核实

| 检查 | 结果 |
| --- | --- |
| cargo build -p zio-cli | 通过（约 1 分钟），9 条 warning |
| cargo test -p zio-cli --test package_manager_contract | 9/9 通过 |
| zio examples/basics.zio | 通过 |
| zio tools/zio/pkg-registry.zio | registry ok: 0 packs, 0 archive entries |
| pkg pack 同内容、只 touch 一个文件后重打 | 两个 sha256 不同 |
| pkg add rill（无约束） | manifest 写成精确 0.9.9 |
| 改 manifest 加依赖后 pkg install | 只按旧 lock 装，新依赖不装 |
| 破坏缓存文件后 pkg install | 仍打印 cached，不校验 |
| cargo test --workspace --all-features | 在 zio-lang 链接阶段失败；仓库实际口径需要 --exclude zio-lang |
| Rust 代码规模 | 约 98,285 行 / 205 文件 |
| Zio libs/examples | 约 6,981 行 / 41 文件 |
| docs | 138 文件；docs/plan/history 99 文件约 1.3MB |

### 2.3 不能作为前提的旧事实

- 旧计划里的 **v0.2.2 当前发布**、**WP-01 默认下一包**、**WP-08 未做**、**整数除法截断**、**Astro 静态站点**。
- Multiple Values 不是“未实现”：values、multiple-value-bind、multiple-value-list、nth-value、multiple-value-call 已是核心特殊形式（ADR-050）。剩余是全链路覆盖。
- flet / labels 已是原生特殊形式；libs/std/cl.zio 现在只有 dolist、prog1、prog2、ignore-errors 和两个再导出，不再是 CL 语义权威。
- ZOS 不是空壳：langs/core/src/zos 约 1927 行，special/zos_forms.rs 约 684 行；已有 defclass/defgeneric/defmethod/call-next-method、C3、:before/:after/:around、多分派、slot-value。缺口是完整 MOP，不是“没有对象系统”。
- Astro 已经不是请求期运行时：Dockerfile.zio-site 用 Rust runtime + bun 构建 dist-zio 资源 + .zioge + zio --app；apps/server 是纯 Zio SSR。剩余 Astro 是构建期资源，不是第二套语义服务端。
- Schema / Specification / declare 目前只有设计讨论，没有实现，不能按已有能力写规范。
- block/return-from、catch/throw、tagbody/go 不是既有原生特殊形式；cl.zio 也明写未实现。设计 0.3 把它们列为 Core，是新增工作。
- 完整 CL Lambda List（&optional/&key/&aux/&whole/&environment/&allow-other-keys）尚未有全绿证据；先做能力矩阵。
- Renderer Registry、SSE、WebSocket、调试信息/源码映射、VM 暂停协议目前都没有；它们是新建工作，不是接线工作。
- 全仓没有 package.zio；registry/packs.zio 仍是空 :packs {}；pkg/registry 供应链尚未开始。
- 全量门 cargo test --workspace --all-features 在本机 2026-11-26 会在 zio-lang 链接阶段失败；必须先统一口径。

### 2.4 三个执行面

| 执行面 | 现状 | 目标 |
| --- | --- | --- |
| eval.rs | 1,866 行 AST evaluator | 只做 bootstrap / 受限验证 |
| interpreter.rs | 2,016 行元循环 | 明确降级为教学/引导，或删除；不能是第二套权威 |
| vm/engine.rs | 3,839 行 VM | 唯一权威执行面 |

image save/run 仍走 bootstrap::eval_source（commands.rs:207/507），脚本走 bytecode::run_source；B08/R01 必须把 image/eval/hooks 逐步改走 VM。

## 3. 目标

### 3.1 工程化目标

1. **包优先**：registry、site、mcp、pkg、测试与构建工具逐步成为 Zio package；Rust 只保留不可替代的机制。
2. **Rust 变薄**：VM、GC/堆、值布局、OS、FFI ABI、加密/压缩、bootstrap reader 之外的 Rust 新增必须过 ADR。
3. **FFI 生态**：构建期把 JS、Rust、Python、Zig 的包 vendor 进来、锁定、生成桥；运行时不联网解析包管理器。
4. **target 化交付**：同一 package 支持 script、webapp、desktop、firmware；target 与 IO profile 绑定。
5. **包管理工程化**：manifest、lock、传递依赖、workspace、publish、缓存完整性、跨 target 复现。
6. **供应链可用**：官方 registry 至少有 zio/numa、zio/rill、zio/mcp 三个真实包；发布 CI 校验 sha。
7. **构建可复现**：确定性 pack、内容摘要缓存、二次构建 no-op、跨 target 不串。
8. **版本/发布/CI 可信**：0.7.3 版本事实、tag、CHANGELOG、npm 身份、build-info 一致；CI 覆盖包合同与站点资源构建。

### 3.2 语言目标

1. **CL 核心原生化**：defun、defmacro、defvar、defparameter、defconstant、flet、labels、function/#'、funcall、apply、block/return-from、catch/throw、tagbody/go、unwind-protect、values 家族、condition/restart 属于语言规范。
2. **Lisp-2 一致模型**：defun 与 defn 都进函数命名空间；必须明确值回退去留；defmacro 有独立宏命名空间，不靠双写两个槽。
3. **Multiple Values 是 ABI**：零值/单值/多值、Primary Value、尾调用、控制转移、Condition/Restart、Effect、Fiber、Native、FFI、image、REPL 全链路。
4. **完整 Lambda List**：Ordinary / Generic Function / Macro Lambda List 统一参数描述；&optional、&rest、&key、&allow-other-keys、&aux、&whole、&environment 逐项有合同。
5. **统一控制模型**：Continuation、Condition、Handler、Restart、Effect、Fiber、Scheduler、Scope 各司其职；不引入静态 Effect Row Type 作为前提。
6. **数据模型**：List、Vector、Set、Record、Array 的语义、相等性、哈希、打印、序列化必须定义；Reader 与 Macro 分离。
7. **Schema / Specification / declare**：作为动态约束/契约系统，先做最小可用，不把“声明”冒充“已验证”。
8. **ZOS / MOP**：对象系统属于语言；补齐 compute-applicable-methods、method-combination 自定义、initialize-instance/slot-missing、类重定义/实例迁移等缺口。
9. **Canonical surface**：CL 名作为语义所有者；Zio 别名用宏实现；禁止两套同名语义并存。
10. **宏系统**：quasiquote/unquote/splicing、procedural/pattern macro、macro environment、source mapping、可追踪展开。

### 3.3 Runtime 目标

1. **VM 是唯一权威执行面**：REPL、CLI、浏览器、MCP、Debugger 不允许各自建立语言实现。
2. **image 与脚本一致**：image save/run、eval、hooks 逐步走 VM；AST 只保留 bootstrap/受限验证。
3. **控制/并发**：Continuation、Condition/Restart、Effect/Handler、Fiber/Scheduler/Scope 进入 Runtime 合同。
4. **Runtime Event**：ExecutionStarted/FormRead/MacroExpanded/FunctionCalled/FunctionReturned/MultipleValuesReturned/MethodDispatched/EffectPerformed/HandlerEntered/FiberSpawned/FiberSuspended/FiberResumed/ConditionSignaled/RestartSelected/GCStarted/GCCompleted/ExecutionCompleted。
5. **可观察性**：Trace 关闭时不构造完整事件载荷；开启时有资源上限、采样、敏感信息过滤、稳定 ID。
6. **调试信息**：字节码源码映射、断点、单步、调用栈、变量、Fiber 切换；没有这些不做 Debugger UI。

### 3.4 Web / Explorer / Live 目标

1. **Zio Web 是 package**：HTTP、Router、Request Context、Session/Auth、Middleware、SSR、Streaming、SSE、WebSocket、Static Assets、Cache；HTTP handler 是普通 Zio 函数。
2. **内容与 Renderer 分离**：Content Data、Page Composition、View Module、Renderer、Browser Enhancement 分层；同一内容可呈现为文档、2D 地图、3D 空间、Agent 文本、实验。
3. **Renderer Registry**：text/code/editor/diagram/graph/terminal/trace/inspector/experiment/3d-scene/runtime-view；每个 renderer 有 id/version/input-schema/render/client-assets/capabilities。
4. **Explore API**：describe/search/read/relations/analyze/expand/compile/execute/observe/inspect/debug/resume/cancel/modify；统一 ExploreResult（request-id/session-id/run-id/image-digest/revision/status/result/diagnostics/output/events/resource-usage）。
5. **Debugger**：Breakpoint、Step Into/Over/Out、Continue、Stack、Variables、Watch、Trace、Condition、Restart、Fiber；依赖 R02/R03。
6. **Live**：SSR 首屏可读、无 JS 可用；渐进增强；2D 默认、3D 可选；多版本 /v/<version>/<lang>/；内容/用户偏好/学习进度/实验/Agent 会话分离。
7. **三环境隔离**：Server Environment（最小服务端权限）、User Session（独立授权）、Agent Session（单独授权）；用户代码不得在 SSR 生产环境执行。
8. **zioge**：环境镜像包含 runtime requirements、language modules、definitions/classes/generic functions、documentation、content graph、examples、experiments、resources、application entry；可本地运行、REPL、Web 服务、实验环境、MCP、应用交付。

### 3.5 文档/治理目标

1. active 文档只写当前事实；历史全文保留，但不再是默认入口。
2. 设计文档有唯一所有者；ADR 记录决策，不记录实现进度。
3. 版本、tag、CHANGELOG、npm 身份、build-info 同步。
4. 每个工作包有合同、验收命令、证据边界。

### 3.6 非目标

- 不要求活动堆热切换 GC。
- 不做任意外语源码转译（JS/Python/Rust/Zig 源码转成 Zio，或反向）。
- 不建立中央包服务；registry 是索引文件 + 构建产物。
- 不把 LLM/agent 策略固化进语言核心。
- 不在本阶段重写 VM；先稳定语义边界和包边界。
- 不删除 docs/plan/history/。
- 不为了“架构图好看”立即拆 11 个 Rust crate；先逻辑边界，后物理拆分。

## 4. 冻结决策

以下是与用户已对齐、后续 agent 不应重新讨论的决策：

1. **数据字面量现状先行**：(...) list，[...] vector，{...} map，#(...) vector，#{...} set。目标候选 #() set / #{} record 尚未冻结，先写 ADR（语法判别、相等性、哈希、打印、image/wire），ADR 通过后一次性迁移；ADR 前不得改 reader。
2. **std 内置**：std 不进 registry、不进 lock，(require :std.core) 直接解析 runtime 内建。numa、rill 是包。
3. **包名与来源**：
   - 官方 Zio 包：zio/name；numa 是 zio/numa 的官方短名，lock 写全名。
   - 第三方 Zio 包：vendor/name。
   - 外部生态：#js/name、#js@scope/name、#py/name、#rust/name、#zig/name。
   - std 保留。
4. **package.zio 严格 declarative**：读取宏只做语法糖；manifest 不执行任意代码；未知形式拒绝并带 span。
5. **module.zio 可选**：需要显式 export / 能力边界时才写；package.zio 优先。
6. **scripts 两者都支持**：scripts/ 是约定目录，(script ...) 是稳定名字；package.zio 优先。
7. **IO 命名全大写**：IOHost、IOProfile、IOStream、IOResource、IOError、IOCapability。Rust 侧接受 clippy 的 acronym allow。
8. **target feature 可进 reader**：#+feature / #-feature 只来自 target + lock；未知 feature 直接报错；只用于平台适配，不用于语言语义分叉。
9. **VM 是唯一权威执行面**：AST 只用于 bootstrap 和受限验证；image save/run、eval、hooks 逐步改走 VM。
10. **FFI 是构建期依赖**：外部包在构建期 vendor + lock + 生成桥；运行时不跑 npm/pip/cargo。
11. **版本独立**：numa、rill 独立 semver；:runtime 约束保证兼容。
12. **历史只迁移不删除**：旧计划、旧规格、旧验收移入 docs/plan/history/；不保留兼容别名页。
13. **Canonical surface**：CL 名是语义所有者；Zio 别名只做宏/再导出；同一语义不允许两套实现长期并存。
14. **kernel/package 边界**：Rust 只保留 VM/GC/堆/值布局/OS/FFI ABI/crypto/compression/bootstrap reader；Web、Explorer、Debugger、MCP、Image 工具是 Zio package 或 host adapter，除非 ADR 证明必须进 kernel。
15. **package-first 是工程基线**：设计 0.3 是语言/运行时/Web 产品架构，从属于本计划；不能把 Package 降成架构图里的一格。
16. **0.7.3 是计划基线**：代码/发布面在 C13 完成前仍是 0.7.1；不得混用两个版本口径。

## 5. 目标架构

### 5.1 逻辑层与物理位置

| 逻辑层 | 现阶段物理位置 | 职责 |
| --- | --- | --- |
| Kernel | langs/core、langs/cli（只留 launcher） | VM、GC/堆、值、reader bootstrap、OS、FFI ABI、加密/压缩 |
| Packages | libs/* | std 内建模块、numa、rill、mcp、pkg、registry、site |
| Hosts | contribs/* | JS/Python/Rust/Zig/process/http 宿主适配 |
| Targets | package 内 targets/ | script、web、desktop、firmware 构建画像 |
| Apps | apps/* | 组合与启动器，不承载语言语义 |
| Registry | registry/ + libs/registry | 索引数据与发布工具 |

物理目录第一阶段不整体改名：先改内容归属。后续如要统一为 kernel/、packages/，再单独迁移。

### 5.2 源内容迁移

| 现在 | 目标 | 说明 |
| --- | --- | --- |
| langs/mcp | libs/mcp | JSON-RPC/stdio 是 host 面，工具实现用 Zio |
| langs/cli/src/pkg.rs | libs/pkg | 解析、锁、缓存、发布用 Zio；Rust 只留启动薄壳 |
| apps/server | libs/site | site 是 package 的一个 target，不再是独立应用 |
| registry/ | libs/registry + 数据 | 校验、发布、查询用 Zio |
| libs/plugins | contribs/plugins 或独立仓库 | 领域能力包不放进语言内置包 |
| libs/std | 内建 std | 随 runtime 发布，不参与依赖解析 |
| libs/numa、libs/rill | 独立 package | 独立版本、独立发布 |
| apps/site Astro 页面/组件/布局 | 删除（构建期保留资源管线） | 请求期已是 Zio SSR |

### 5.3 package 目录

~~~text
libs/rill/
  package.zio
  src/
    cli.zio
    parse.zio
  scripts/
    build.zio
    test.zio
  targets/
    script.zio
    web.zio
  test/
  docs/
  assets/
~~~

module.zio 可选，放在需要显式 export / 能力边界的模块目录。

### 5.4 package.zio 草图

~~~lisp
(package zio/rill
  (version "0.8.0")
  (runtime ">=0.8 <0.9")

  (module rill.cli
    (source "src/cli.zio")
    (export rill-grove-spec))

  (dependency zio/numa "^0.8")
  (dependency #js/date-fns "^3")
  (dependency #py/numpy "^1.26")

  (script build "scripts/build.zio")
  (script test  "scripts/test.zio")

  (target script
    (entry rill.cli/main)
    (io host)
    (capability filesystem)
    (capability process))

  (target web
    (entry rill.cli/main)
    (io browser)
    (feature dom)
    (feature fetch)))
~~~

规则：

- 只用完整单词：package、module、dependency、script、target、entry、capability、feature、asset、limit。
- (dependency #js@scope/name "^1") 与 (package/js ...) 都归一到同一个 PackageRef；后者只是糖。
- (entry module/function) 是“最终执行对象”的声明，解析到模块里的函数值。
- 任何未知形式、函数调用、eval 在 manifest 中拒绝，带源码 span。

### 5.5 lock 草图

lock 是生成物，不需要宏；每个 artifact 按 target 记录：

~~~lisp
(lock
  (package zio/rill
    (version "0.8.0")
    (source "registry")
    (artifact linux-x86_64 "sha256:...")
    (artifact aarch64-apple-darwin "sha256:..."))

  (package #js/date-fns
    (version "3.6.0")
    (source "npm")
    (artifact bundle "sha256:...")))
~~~

### 5.6 target 与 IO

target 至少四块：runtime、IO profile、feature、limit。

~~~lisp
(target firmware
  (runtime bytecode)
  (io firmware)
  (feature no-threads)
  (feature no-dynamic-eval)
  (entry app.main/start)
  (limit flash "4MB")
  (limit ram "512KB"))
~~~

IO 分层：

~~~text
语言层   (perform ...) / (handle ...)
运行时层 IOProfile（target 选定）
宿主层   IOFile / IONetwork / IOProcess / IOClock / IORandom ...
实现层   IOBufferHost / IOVfsHost / IOStdHost / IOFirmwareHost
~~~

IOHost 是底部 handler，不是用户 API；新代码依赖窄接口。Algebraic Effects 与 IO 不竞争：Effects 表达“需要什么”，IOHost 执行“怎么落到底层”。直接 host/read-file 与 (perform (read-file ...)) 只能有一条长期主路径，迁移表必须写清楚。

### 5.7 FFI

- 外部依赖写在 dependency，来源由 # 前缀区分。
- 构建期解析、下载、校验、vendor、生成桥；运行时不再联网解析。
- 先做 wrapper package，再做自动绑定，不做源码转译。
- 统一 handle/owner/callback/error/async/capability 协议。
- 第一优先：JS（QuickJS/浏览器）、Rust（生成 bridge crate）。Python 用 sidecar；Zig 用 C ABI/WASM。
- Multiple Values 过 FFI 的 ABI 必须先定义：单值 fast path、多值打包、回调、异步、错误。

### 5.8 包管理 v2

必须补齐：

- 确定性 pack（mtime/uid/gid 归零、排序、排除规则）。
- 无约束 add 写 ^X.Y，精确版本只进 lock。
- install 核对 manifest 与 lock。
- 缓存摘要校验；pkg verify；pkg clean --unused。
- 传递依赖、环检测、冲突报双方约束。
- workspace / path 依赖 / 共享 lock。
- pkg publish + CI 索引校验。
- lock 按 target 记录 artifacts。
- :runtime 兼容检查。
- 版本同步到 0.7.3 后，包合同与 npm 身份一起验收。

### 5.9 语言管线与 canonical surface

~~~text
Source
  → Reader
  → Syntax Objects
  → Macro Expander
  → Resolved Forms
  → Analyzer
  → Core IR
  → Compiler
  → Bytecode
  → VM
~~~

- Reader 与 Macro 分离；Syntax 与 Datum 分开；宏展开带 source mapping。
- CL 名是语义所有者；Zio 别名只做宏/再导出。
- 不允许 try 与 handler-bind、return 与 return-from、defn 与 defun 各自形成长期两套语义。
- 数据模型先定义相等性/哈希/打印/序列化，再实现字面量。

### 5.10 Runtime Event 与 Explorer

RuntimeEvent 由 Runtime 产生，不由程序打印伪造。事件至少包含：event-id、run-id、session-id、timestamp、fiber-id、parent-id、payload、source-span。Trace 关闭时不构造完整 payload；开启时限制条数/字节/敏感字段。

Explore Service 是 Web、IDE、MCP、Agent、Debugger 的共同服务层；ExploreResult 统一携带 request-id/session-id/run-id/image-digest/revision/status/result/diagnostics/output/events/resource-usage。协议先写 ADR，再实现。

### 5.11 Web / Live

- Zio Web 是 libs/web package，不是新的 Rust 内核；HTTP handler 是普通 Zio 函数。
- 首屏 SSR 无 JS 可读；普通查询/提交走 HTTP，长输出走 SSE，高频双向走 WebSocket，3D 在浏览器本地渲染。
- 内容与 Renderer 分离；同一内容 ID/版本/关系可被文档、2D、3D、Agent、MCP 共享。
- 三环境隔离：Server / User Session / Agent Session；用户代码不在 SSR 进程执行。
- 多版本 /v/<version>/<lang>/；缓存按内容摘要、语言、个性化上下文区分。

### 5.12 文档所有权

新建文档前先填所有权矩阵：现有文档升级为权威、只作历史、还是删除。至少需要五份权威面：

| 主题 | 当前权威入口 | 配套材料 |
| --- | --- | --- |
| 语言语义 | [语言标准与构想](../design/language-standard.org)，采纳状态见 [ADR](../design/adrs.org) | [语言参考](../book/language-reference.org)解释可用语义，[ZOS](../design/zos-spec.org)持对象系统细则。 |
| Runtime | [系统架构](../design/zio-architecture.org) | [求值、编译与控制合同](../design/eval-pipeline.org)持执行细则，[zioge](../design/zioge.org)持镜像合同。 |
| 分发包与工程交付 | [包设计](../design/packages.org) | [FFI](../design/ffi.org)持互操作合同；manifest、lock、target 等新决策落实到对应 ADR。 |
| Web 与 Explorer | [统一探索协议](../design/exploration.org) | [官网星图设计](../design/site-star-map.org)持展示与导航；SSR 部署入口见[部署](deployment.md)。 |
| 实施与证据 | [本计划](README.md) | 阶段和工作包在本文件；实跑记入[特性矩阵](feature-matrix.md)，发行记入[发行](release.md)。 |

不能把设计 0.3 直接复制成四份新文档而留下旧文档，制造第二套真理。

## 6. 清理任务

清理任务的共同验收：**删除后不留下死引用；可以回滚；不改语言语义；不删历史全文。**

| ID | 优先级 | 对象 | 动作 | 验收 |
| --- | --- | --- | --- | --- |
| C01 | P0 | 旧 active plan 文档 | 已完成战役移入 history/；重写 README/roadmap/baseline/work-packages/feature-matrix/release/deployment | rg -e v0.2.2 -e WP-01 -e 整数除法 docs/plan 只命中 history 或明确历史注记 |
| C02 | P0 | Astro 页面/组件/布局、根 Dockerfile | 请求期已 Zio；先真浏览器验收，再删构建期 Astro 页面；保留 content/scripts/styles/public 资源管线 | Dockerfile.zio-site 构建通过；rg -e astro -e Base.astro -e pagefind 无 active 请求期引用 |
| C03 | P1 | future-call / promise / chan / send! / recv! | 0.8 删除或移入兼容包；先迁站点 demo、测试、host 全局面 | ADR；rg -e future-call -e chan -e send! -e recv! 只剩 history/兼容包 |
| C04 | P1 | libs/plugins | 移到 contribs/plugins 或独立仓库；更新 require/测试/文档 | rg -e libs.plugins -e libs/plugins 无 active 引用；插件合同绿 |
| C05 | P2 | .zio-image convert 与旧 codec | 设移除窗口（0.8 或 1.0）；到期删 | CLI 不再写/读旧格式；迁移说明保留 |
| C06 | P0 | 9 条 warning / 未用依赖 | 修 scoped、exact_zero、unused Mutex/mut、noop clone、itertools、测试 unused | cargo build -p zio-cli 无 warning |
| C07 | P0 | CI -A dead_code | 去掉 allow，修干净 | clippy 无 dead_code 漏网 |
| C08 | P2 | @lszio/* npm 名 | 先发 @zio-lang/*，旧名 deprecation 周期 | release job 双名/迁移说明 |
| C09 | P2 | 旧 benchmark 结果 | 移到 benchmarks/history/，active 只留新口径 | README 标历史；无旧数字冒充当前 |
| C10 | P0 | 发行事实 | 0.7.3 版本同步、tag/发布决策、release 页对齐 | git tag 与 release 文档一致 |
| C11 | P1 | 站点/状态/包管理 CI 缺口 | 增加 assets build、project-status --check、package 合同、pack 确定性、0.7.3 版本断言 | CI 全绿；新增 job 可见 |
| C12 | P1 | 空 registry | 用真实 zio/numa、zio/rill、zio/mcp 替换；validator 至少要求 1 个 pack | pkg install 从官方 registry 可装 |
| C13 | P0 | 0.7.3 版本同步 | Cargo.toml 6 处、npm 2 处、build-info、check-build-info、CHANGELOG、docs/plan | rg 0.7.1 只命中历史实测/说明；构建与站点检查通过 |
| C14 | P0 | 设计文档所有权与过期入口 | 建所有权矩阵；旧 design/plan 标历史；不新建重复权威文档 | 每个主题只有一个 active 入口；链接检查通过 |

**不要删**：docs/plan/history/、ADR 历史、CL 别名（ADR-044/053）、AST bootstrap、元循环教学面。它们要迁移/收缩，不是清空。

## 7. 建设任务

### 7.1 工程化 / package

| ID | 任务 | 产出 | 验收 |
| --- | --- | --- | --- |
| P00/B01 | 架构决策包 | ADR-054 包身份/来源；ADR-055 package.zio；ADR-056 target/IO；ADR-057 FFI；ADR-058 数据字面量；ADR-059 Lisp-2/MV 修订 | 已采纳；无竞争文档 |
| P01/B02 | package 解析器 | libs/pkg 读取声明树；严格白名单；span | 新合同：未知形式/执行形式拒绝 |
| P02/B03 | 包管理 v2 | 确定性 pack、缓存校验、manifest 对账、传递/workspace/publish | 新合同 + clean HOME 安装 |
| P03/B04 | registry 供应链 | 官方 numa/rill/mcp pack；发布 CI | 索引 sha 与产物一致 |
| P04/B05 | target/IO | IOHost/IOProfile/target 解析；构建期能力检查 | web/script/firmware 三个 profile 合同 |
| P05/B06 | FFI | #js@scope/name 解析；JS/Rust 桥；vendor/lock；MV ABI | 真实 JS/Rust 库调用；目标能力拒绝 |
| P06/B07 | 源迁移 | mcp/pkg/registry/site 变 package；Rust 薄壳 | 旧入口命令不变；Rust 行数下降 |
| P07/B12 | 构建缓存 | 包图构建图、内容摘要缓存、确定性产物 | 二次构建 no-op；跨 target 不串 |

### 7.2 语言

| ID | 任务 | 产出 | 验收 |
| --- | --- | --- | --- |
| L01/B09 | Lisp-2 统一 | defn/defun 都进函数命名空间；值回退去留；ADR-044 修订 | 合同覆盖变量/函数槽、#'、调用、let 遮蔽、迁移 |
| L02 | CL 控制结构 | block/return-from、catch/throw、tagbody/go、unwind-protect 原生语义 | 合同覆盖非局部退出、清理、MV、condition/effect |
| L03/B10 | Multiple Values ABI | 从线程局部 pending 改为显式 ReturnValues/调用协议；全链合同 | 零值/单值/多值、尾调用、control、effect、native、FFI、image、REPL |
| L04 | 完整 Lambda List | Ordinary/GF/Macro 统一参数描述 | &optional/&rest/&key/&allow-other-keys/&aux/&whole/&environment 逐项 |
| L05 | 数据模型与 Reader | List/Vector/Set/Record/Array 语义；reader/printer/equal/hash/wire | 字面量 ADR 后一次性迁移；旧 image 兼容或版本化 |
| L06 | Schema/Specification/declare | 动态约束/契约最小实现 | 先包/最小钩子；不阻塞 L01-L05；声明不等于验证 |

### 7.3 Runtime

| ID | 任务 | 产出 | 验收 |
| --- | --- | --- | --- |
| R01/B08 | VM 权威化 | image save/run/eval/hooks 走 VM；interpreter.rs 定去留 | 同一程序脚本/image 结果一致；AST 只 bootstrap |
| R02 | Runtime Event | 事件模型、ID、payload、采样、脱敏、上限 | Trace 开关行为合同；Debugger/Explorer 可用 |
| R03 | 控制/并发 | Continuation/Condition/Restart/Effect/Fiber/Scheduler/Scope 整合 | 控制转移、清理、取消、预算、Fiber 合同 |
| R04 | ZOS/MOP | 补 compute-applicable-methods、method-combination、initialize-instance/slot-missing、类重定义/实例迁移 | ZOS 合同；不要求一次做完全部 MOP |

### 7.4 Web / Explorer / Live

| ID | 任务 | 产出 | 验收 |
| --- | --- | --- | --- |
| W01 | Zio Web runtime | libs/web：HTTP/Router/Request Context/Session/Auth/Middleware/SSR/SSE/WS/Static/Cache | 无 JS 首屏；SSE/WS 合同；用户代码隔离 |
| W02 | Renderer Registry | 内容数据、页面组合、view module、renderer、client assets | 同一内容多 renderer；未知 renderer 拒绝 |
| E01 | Explore API | describe/search/read/relations/analyze/expand/compile/execute/observe/inspect/debug/resume/cancel/modify | ExploreResult 合同；Web/MCP/Agent 共用 |
| E02 | Debugger | Breakpoint/Step/Stack/Variables/Watch/Trace/Condition/Restart/Fiber | 依赖 R02/R03；无调试信息不做 UI |
| S01 | Live Site | 首页/学习/探索/Play/Debug/Build；/v/<version>/<lang>/；多语言 | 真实浏览器验收；无 JS 可读 |
| S02 | zioge Site Image | 页面镜像、资源、内容图、版本交付 | 无 checkout 启动；版本/构建戳真实 |

### 7.5 文档 / 交付

| ID | 任务 | 产出 | 验收 |
| --- | --- | --- | --- |
| D01/B11 | 文档与 ADR | 五份权威面 + 站点内容同步 + 示例实跑 | 链接检查；每个主题唯一 active 入口 |
| D02 | 发布/CI | 0.7.3 版本、tag、CHANGELOG、npm、build-info | CI 全绿；版本断言 |

## 8. 阶段计划

阶段不是瀑布：P1 的包工作与 L01/L03/L05 的 ADR 可以并行；但每个阶段有退出条件，不能拿后一阶段的 UI 成功掩盖前一阶段的语义缺口。

### Phase 0：基线复位与版本对齐（约 1 周）

- C13 0.7.3 版本同步；C01 文档复位；C06 warning；C07 dead_code；C10 发行事实；C14 文档所有权。
- 统一全量门命令（--exclude zio-lang 或修 pyo3）；修 AGENTS.md 与 CI 口径。
- 输出：active 文档可信；版本事实一致；构建无 warning；tag/发布状态明确。

**退出条件**：后续 agent 按 docs/plan/README.md 开工不会再撞上 0.6/0.7.1 旧事实；0.7.3 只在 C13 完成后使用。

### Phase 1：包与语义合同（约 2–3 周）

- P00/B01 ADR：包身份、package.zio、target/IO、FFI、数据字面量、Lisp-2/MV 修订。
- P01 package 解析器；P02 包管理四个正确性修复；P03 registry 三个真实包；P04 script/web/firmware profile 骨架。
- L01/L03/L05 先写失败合同与 ADR，不要求在 Phase 1 完成全部实现。
- 输出：package.zio 可解析；确定性 pack；add caret；install 对账；缓存校验；官方至少 3 个包可装。

**退出条件**：干净 HOME、离线复装通过；同一输入两次 pack sha 相同；manifest/lock 对账通过；ADR 已采纳。

### Phase 2：语言地基（约 3–5 周）

- L02 CL 控制结构；L04 完整 Lambda List；L03 MV ABI 全链；L05 数据模型迁移（若 ADR 通过）。
- R01 VM 权威化（image/eval/hooks）；R02 Runtime Event；R03 控制/并发；R04 ZOS/MOP 最小缺口。
- L06 Schema/Spec 只做最小钩子，不阻塞。
- 输出：脚本/image 同 VM；MV 合同全绿；CL 控制合同；Runtime Event 可用；interpreter.rs 去留明确。

**退出条件**：没有第二个权威执行面；MV 不依赖线程局部隐式状态；block/catch/tagbody 与 unwind-protect/condition/effect 的交互有合同。

### Phase 3：工程化交付（约 3–4 周）

- P05 FFI（JS/Rust 优先）；P06 mcp/pkg/registry/site 迁 package；P07 构建缓存。
- C02 Astro 构建期退役；C03 future/chan 移除；C04 plugins 迁出；C05 image 窗口决策。
- target web/script/firmware 可用；Rust 新增受 ADR 约束。
- 输出：真实 JS/Rust 库可用；至少两个 Zio package 承担原 Rust 工具；二次构建 no-op。

**退出条件**：包管理、FFI、target 三条工程链在干净环境可复现；旧入口命令不破。

### Phase 4：Web / Explorer（约 4–6 周）

- W01 Zio Web runtime；W02 Renderer Registry；E01 Explore API；S01 Live 静态/交互基础。
- E02 Debugger 只在 R02/R03 完成后启动；先做 Condition/Restart 可视化，再做完整单步。
- 三环境隔离、SSE/WS、内容/用户状态分离、多版本/多语言。
- 输出：无 JS 首屏；同一内容多 renderer；Explore API 被 Web/MCP/Agent 共用；Debugger 有真实断点/栈。

**退出条件**：真实浏览器验收；用户代码不在 SSR 进程执行；没有伪造 Trace；版本/构建戳真实。

### Phase 5：Live / 生态（持续）

- 3D renderer、Language Explorer、Runtime Explorer、Data Explorer、Concept Explorer。
- Agent 探索、MCP、多版本/多语言、zioge 应用化交付、桌面/固件 target、AOT/性能。
- 输出：可交付的语言环境，而不是单页官网。

**退出条件**：不阻塞 P0–P4；每个新增能力有合同和真实证据。

### 并行与门禁

| 车道 | 内容 | 不能提前 |
| --- | --- | --- |
| A 包/构建 | P01–P07、C12、C13 | 不依赖 MV；应最早启动 |
| B 语言/运行时 | L01–L06、R01–R04 | 不能拿 Web 成功替代语义合同 |
| C Web/Explorer | W01–W02、E01–E02、S01–S02 | E02 不早于 R02/R03；S01 不早于 W01 最小可用 |
| D 文档/发布 | C01、C10、C13、C14、D01、D02 | 每个阶段末必须复位事实 |

## 9. 验收矩阵

至少这些命令必须在当前 checkout 实际运行并记录：

~~~sh
cargo build -p zio-cli
cargo test -p zio-cli --test package_manager_contract
cargo test -p zio-core --test lisp2_contract
cargo test -p zio-core --test multiple_values_contract
cargo test -p zio-core --test self_hosting
RUST_MIN_STACK=134217728 cargo test --locked --workspace --all-features --exclude zio-lang
RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang
bash tools/project-status.sh --check
~~~

包管理新增：

~~~sh
# 同一输入两次 pack，sha 必须相同
zio pkg pack libs/rill -o /tmp/a.tar.gz
zio pkg pack libs/rill -o /tmp/b.tar.gz
sha256sum /tmp/a.tar.gz /tmp/b.tar.gz

# 干净 HOME、官方 registry、离线复装
ZIO_HOME=/tmp/zio-home zio pkg install --frozen --offline

# manifest/lock 对账
# 手改 manifest 加依赖后 install 必须装上
~~~

版本/文档：

~~~sh
# C13 完成后，0.7.1 只应出现在历史实测/说明中
rg -n "0\.7\.1" Cargo.toml contribs/node docs/plan README.md CHANGELOG.md
# 每个主题只有一个 active 入口
rg -n "当前|已验证|下一版本" docs/plan docs/design | head
~~~

站点：

~~~sh
bun apps/site/scripts/build-assets.mjs
# 真实浏览器打开 /、/syntax/、/reference/、/map/、实验页
~~~

报告只写实际运行的命令与结果；旧数字、源码推断、设计目标分别标明。

## 10. Agent 工作协议

1. **先读本文件，再读 design，最后读代码。** 不按旧 plan 开工。
2. **版本口径**：C13 将工作区从 0.7.1 对齐到 0.7.3。版本基线见[实现基线](implementation-baseline.md)，标签与发行事实见[发行说明](release.md)。
3. **一次只做一个任务**；先写失败合同，再实现，再迁移调用方。
4. **不改语言语义而不写 ADR**：字面量、MV、defn、CL 控制结构、canonical surface 都先 ADR。
5. **不伪造状态**：没有实跑就写“未运行”；不要用旧测试记录冒充本轮验证。
6. **Rust 新增需过内核边界**：VM/GC/值/OS/FFI ABI/crypto/compression 之外，先证明为什么不能用 Zio。
7. **package-first**：新增工具/服务优先做成 Zio package；不要把 Web/Explorer/Debugger 塞进 kernel。
8. **不提前做 Debugger**：E02 必须等 R02/R03 的调试信息和暂停协议。
9. **迁移不删历史**；旧文档全文进 history/，旧代码删除前先找消费者。
10. **提交前跑定向合同 + 全量门**；版本按 AGENTS.md 纪律 bump。
11. **交付即证据**：命令、退出码、关键输出、未测边界。

## 11. 风险与待决

| 风险 | 说明 | 处理 |
| --- | --- | --- |
| 版本双口径 | 实施前计划为 0.7.3、源码为 0.7.1 | C13 已对齐源码与产物版本；CI 断言，发行状态单独记录 |
| 数据字面量 | 现行 #() vector/#{} set；目标候选 #() set/#{} record | ADR-058；语法判别/相等/打印/序列化；ADR 前不改 reader |
| MV 与 continuation | ADR-050 明确不跨 call-cc；设计 0.3 要求全链 | 先裁决 CL catch/throw vs Scheme call/cc；再改 ABI/ADR |
| defn 语义 | 改成函数命名空间是破坏性变更 | ADR-044 修订；先合同后实现；给迁移窗口 |
| CL 控制结构 | block/catch/tagbody 与 unwind-protect/condition/effect 交互复杂 | L02 单独 ADR + 合同；不塞进现有 try |
| 空 registry | 0 packs，供应链不存在 | P03 先做三个真实包；validator 要求至少 1 pack |
| kernel 膨胀 | 设计 0.3 的模块表容易被实现成 Rust crate | 冻结 kernel/package 边界；逻辑模块不立即拆 crate |
| Debugger 依赖 | 没有调试信息/暂停协议 | E02 等 R02/R03；先 Condition/Restart 可视化 |
| Web 隔离 | README 声明不等于合同 | 三环境合同 + 真实代码执行测试 |
| 文档重复 | 新四份文档可能与旧文档冲突 | C14 所有权矩阵；五份权威面；不复制旧文 |
| 全量门 | --all-features 在本机会挂 zio-lang | Phase 0 统一 --exclude 或修 pyo3 |
| Astro 边界 | 请求期已 Zio，构建期仍有 Astro | C02 只退构建期页面，保留资源管线；真浏览器验收 |

## 12. 第一批任务（按顺序）

1. **C13**：0.7.3 版本同步（Cargo 6 处、npm 2 处、build-info、check-build-info、CHANGELOG、docs/plan）。
2. **C01/C06/C07/C10/C14**：文档复位、warning、dead_code、发行事实、文档所有权。
3. **B01/P00 ADR**：包身份、package.zio、target/IO、FFI、数据字面量、Lisp-2/MV 修订。
4. **P02 的四个正确性修复**：确定性 pack、add caret、install 对账、缓存校验；先写失败合同。
5. **P03/C12**：用真实 zio/numa、zio/rill、zio/mcp 填 registry；发布 CI 校验 sha。
6. **P01**：package 解析器 + 严格白名单合同。
7. **L01/L03/L05 合同**：Lisp-2、MV ABI、数据字面量先失败测试，不急着改实现。
8. **P04**：script/web/firmware 三个 target profile 的最小合同。
9. **P06 试点**：把 rill 做成第一个完整 package（package.zio + scripts + target）。
10. **C02**：Astro 构建期退役（真浏览器验收后）。

## 附录 A：2026-11-26 实测记录（0.7.1 checkout）

- 构建：cargo build -p zio-cli 通过，1m09s；warning 包括 scoped / exact_zero 未使用、host Mutex 未用、mut 多余、noop clone、itertools 未用。
- 包合同：9 passed。
- registry：registry ok: 0 packs, 0 archive entries。
- pack 确定性：同内容 touch 后 sha 从 62302f... 变 2dfcac...。
- add：manifest 写入 {:deps {:rill "0.9.9"}}。
- install：手改 manifest 加 foo 后只装 lock 里的 rill；破坏缓存文件仍打印 cached。
- 全量门：--all-features 在 zio-lang 链接阶段失败；--exclude zio-lang 长跑未在本轮完成，后续必须补。
- tag：最新 v0.5.0，workspace 0.7.1。

这些是历史实测记录，不是下一次验收的替代。

## 附录 B：设计 0.3 对齐审计摘要

### B.1 已过期/需重写的判断

| 设计 0.3 的说法 | 实际 |
| --- | --- |
| cl.zio 仍是 CL 兼容层，flet/labels 靠宏，MV 不支持 | cl.zio 99 行；flet/labels 原生；MV 已实现 |
| ZOS 待建 | zos 约 1927 行 + zos_forms 684 行；缺 MOP 细节 |
| Astro 是请求期第二套服务端 | Dockerfile.zio-site + apps/server 已是 Zio SSR；Astro 只剩构建期 |
| 需要从零做 Web | host/http-* 与 Zio SSR 已有；缺 Router/SSE/WS/Renderer |
| MV 只是“补几个函数” | 已实现基础；缺 ABI 化与全链 |

### B.2 真缺口（设计说对了，但要给合同）

- block/return-from、catch/throw、tagbody/go。
- 完整 Lambda List。
- Schema/Specification/declare。
- Renderer Registry、SSE/WebSocket。
- Debugger 的调试信息/暂停协议。
- package.zio、lock、target、registry、FFI。
- image/eval/hooks 走 VM；interpreter.rs 去留。

### B.3 设计内部冲突

1. package-first vs Live-first：Package 只占“Zio System”一格，没有 manifest/lock/target/registry 工作包。
2. 数据字面量：计划冻结现状，设计要交换；record 语法与 set 有歧义。
3. MV ABI：设计要求 continuation/effect/FFI/WASM/image 全链；ADR-050 明确不跨 call-cc。
4. defn：设计要求统一函数命名空间，但没回答值回退去留。
5. 规范名：handler-bind 与 with-handlers/try、return 与 return-from 并存。
6. kernel/package：zio-web/zio-explore/zio-debug 等容易被实现成 Rust crate，违背薄内核。
7. 文档：四份新文档可能与旧文档重复；缺 System & Packages。

### B.4 本计划的处理

- 保留 package-first 作为工程基线；设计 0.3 作为产品/语言架构从属。
- Package 提升为 P01–P07 第一等任务。
- 数据字面量先 ADR-058，不直接交换。
- MV 先裁决 continuation 语义，再改 ABI。
- defn 先 ADR-044 修订。
- Web/Explorer/Debugger 放 P4，E02 不早于 R02/R03。
- 五份权威文档，先所有权矩阵，不复制旧文。

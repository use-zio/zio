# Zio 外部语言引擎适配合同

日期：2026-10-19。状态：方向已确认，协议细节在实现前冻结。本文是 ZIO-027/028/029 的设计合同，不声明已实现。
上游：`2026-10-11-zio-language-toolchain-design.md` §7；相关任务：ZIO-021（Rust/inline）、ZIO-026（Language Profile）。

## 1. 定位与术语

* **engine**：外语运行时，例如 QuickJS、浏览器 JS、Node、CPython、Go runtime、Rust 编译模块。
* **adapter**：宿主侧实现本文协议、把引擎接到 Zio 的组件。
* **profile**：同一语言适配器下的传输/宿主组合，例如 `js/quickjs`、`js/browser`、`js/node`。
* **language descriptor**：Zio 库暴露给 `inline` 与 `engine/*` 的描述值。
* **foreign module**：外语自己的模块/包，由适配器加载；不是 Zio `module`/`require`。

原则：一个通用引擎库，语言差异全部下沉到适配器；bootstrap Rust 与自举 Zio 走同一协议；不支持的组合显式拒绝，不自动 fallback。

## 2. 分层

```text
Zio 程序 / inline
      │
libs/interop/engine.zio        描述符、注册、Zio 侧值与句柄
      │
host primitive                 engine-host：协议、句柄表、预算、取消、进程监管
      │
adapter                        quickjs / browser / node / rust / python / go
      │
foreign runtime
```

* Zio 引擎库不实现外语语义，不做系统调用。
* 适配器不定义 Zio 语义，不自行扩权。
* 外语运行时内部布局、GC 和包管理器不越过适配器边界。

## 3. 引擎描述符

```lisp
{:id "js"
 :language "javascript"
 :dialects #{:js :ts}
 :profiles #{:quickjs :browser :node}
 :adapter-version 1
 :phases #{:run :build}
 :modes #{:expression :function :module}
 :values #{:nil :bool :int :bigint :float :string :bytes :list :map}
 :limits #{:cancel :timeout :memory :output}
 :requires #{:engine-host}}
```

规则：

* `inline` 只接受已导入库暴露的描述值；不是 reader 全局开关。
* 动态描述值与字面量走同一运行函数；LSP 只对字面量 engine/profile 做 injection。
* 每个 profile 单独公布 `phases`/`modes`/能力；描述符不得把某 profile 的能力算到另一个 profile 上。
* 版本分别声明：语言适配器协议、适配器实现、外语运行时、外语制品。

## 4. 协议操作

```text
hello/probe  → 协议版本、引擎版本、支持能力
open         → engine instance（grants、limits、roots、profile）
eval         → value
compile      → artifact handle 或 bytes（build 阶段）
load         → module handle（artifact 或外语模块路径）
call         → value（函数句柄 + 参数）
get / set    → 属性/字段
release      → 释放句柄
cancel       → 取消指定 run
close        → 释放 engine instance
stats        → live handles、内存、用量
```

每次运行带 `run_id`、deadline、输出上限；响应带值/错误/外语 span/用量。协议 v1 使用带标签 JSON：大整数十进制字符串、bytes base64、NaN/Inf 显式标签；后续二进制 profile 不得改变语义。

## 5. 值与所有权

| 类别 | 规则 |
|---|---|
| nil/bool | 直接对应；`undefined` 与 `null` 分别携带标签，不合并 |
| 整数 | i64；超出范围用显式 bigint 标签，不静默截断 |
| 浮点 | 有限值直接传；NaN/Inf 用显式标签 |
| 字符串 | UTF-8；非法编码拒绝 |
| bytes | 显式字节序列，不与 string 混用 |
| 集合 | list/vector/map；map 键限标量/字符串；循环结构拒绝或转句柄 |
| 对象/函数 | 不透明句柄 `(engine_instance, slot, kind)`；跨 engine instance 拒绝 |
| 回调 | 只能显式注册；同步回调绑定调用作用域；异步回调需引擎事件循环/显式 poll；release 后不得回调 |
| Promise/Future | 不作为同步完成值；显式 await/poll |
| 错误 | 类型化：外语类别、消息、外语 span、Zio 调用 span、engine id；不压成字符串 |

所有权：标量复制，句柄借用；适配器负责 release；engine close 必须释放全部句柄；泄漏可观测（`stats`）。镜像/会话不能保存外语活动状态；保存时拒绝或记录引擎需求并丢弃句柄，恢复时旧句柄一律失效。

### 5.1 共享变量与上下文

可以共享，但只有显式模式：

1. **引擎实例上下文（默认）**：同一个 engine instance 的 globals/module context 在多次 `eval`/`call` 之间保留。这是外语自己的上下文，不是 Zio 词法环境。
2. **调用绑定**：`:bindings` 在调用时求值一次，按名称复制进外语调用帧；外语侧修改不回写 Zio。
3. **命名空间句柄**：适配器可暴露 context/namespace handle，通过 `get`/`set`/`call` 显式读写；Zio 变量与外语变量不自动同名绑定。
4. **回调**：Zio 闭包注册为回调时可读取其捕获的 Zio 变量；生命周期绑定 engine/session，release 后拒绝；跨线程回调必须回到 owner 线程或显式 poll 点。
5. **共享 cell/context broker（可选库）**：host-owned、typed、显式 get/set；跨引擎通过 Zio broker 复制或引用，不伪装成普通变量。

不能共享：

* 外语代码隐式读取 Zio 词法/全局环境；必须传参、绑定或回调。
* 跨引擎/跨进程的对象 identity、指针或活内存；sidecar 只能序列化或经 broker。
* 把 Zio `set!` 与外语变量隐式绑成同一 cell；需要时使用显式 shared cell，并声明所有权与同步。
* 镜像/会话保存活动外语上下文；保存时拒绝或记录引擎需求并丢弃句柄。
* `:phase :build` 访问调用者运行时局部变量；只接受显式构建输入。

并发：`Value` 是 `!Send`，Zio 侧同一时刻只有一个 owner 线程；外语线程回调必须 marshal 回 owner，或在显式 poll 点执行。引擎上下文由单一调用序列化访问，不提供并发共享可变状态。

生命周期：活句柄是 root；engine close 释放全部句柄并使回调失效；session close 释放 engine；恢复后旧句柄一律拒绝。

```lisp
(def eng (engine/open js/engine {:profile :quickjs}))
(engine/eval eng "globalThis.counter = 0")
(engine/eval eng "counter += 1")
(engine/eval eng "counter")          ;; 1，同一引擎上下文

(def x 42)
(engine/eval eng #js[[x => x]] {:bindings {:x x}})  ;; 显式复制
```

## 6. 传输 profile

| Profile | 适用 | 要求 |
|---|---|---|
| in-process | 可信 JS（QuickJS）、可信 Rust cdylib | 版本化 C ABI；panic 不跨边界 unwind；target/签名加载前校验；显式 release |
| browser bridge | 浏览器 JS | 页面/Worker 宿主；不可信代码用独立 Worker 并可终止；无 Node API |
| sidecar | Node、Python、Go、不可信 Rust | 子进程 + 协议流；进程组、stdout 协议独占、stderr 诊断；超时 kill；崩溃不 poison Zio 会话 |

同一操作集和值矩阵适用于所有 profile；profile 是能力声明，不是另一套 API。

## 7. JavaScript 与 TypeScript

JS 是一个语言适配器，不是 QuickJS 绑定。

| Profile | 执行 | 提供 | 不提供 |
|---|---|---|---|
| `js/quickjs` | 进程内 QuickJS | 嵌入式脚本、确定性启动、中断/heap 限额 | DOM、Node API、npm |
| `js/browser` | 页面或 Worker 的宿主 JS | DOM/fetch/计时器（按授权）、Worker 终止 | Node 文件/进程、跨页面句柄 |
| `js/node` | sidecar（默认）或显式嵌入 | ESM/CommonJS、Node 内建模块、npm 解析（按 roots） | 浏览器 DOM；跨 profile 句柄 |

共同合同：规定的 ECMAScript 值子集、错误与 span、句柄身份、取消/限额；差异只在 profile 声明的能力。

模块与包：

* `js/node` 明确 ESM/CommonJS 与模块解析根；运行时不联网安装，离线 pack/lock 由宿主管理。
* npm 包不是 Zio 模块；`require :interop.js` 加载适配器库，外语 `import`/`require` 由适配器执行。
* 跨 profile 只保证 ECMAScript 值子集；DOM、Node 内建、npm 不假装跨 profile 兼容。

TypeScript：

* `:dialects #{:ts}` 由适配器用固定转译器（swc/esbuild/tsc 之一，版本与 flags 固定）在 `:phase :build` 或适配器 `compile` 中转为 JS，再交给选定 JS profile 执行。
* 转译产物与 source map 内容寻址；错误映射回 TS 源位置和 Zio 调用位置。
* 类型检查是可选独立步骤，不是 Zio 语义前提；`.d.ts` 不进入 Zio 类型系统，`inline` 绑定显式传值。
* 运行时不依赖系统 `tsc`/PATH；离线 pack 固定转译器与 Node/JS 引擎版本。

## 8. Rust、Python、Go

* **Rust**：固定离线工具链编译版本化 C ABI 模块；可信代码可进程内，不可信代码隔离 worker；runtime 不需要 rustc，产物随 bundle 携带。对应 ZIO-021/R00。
* **Python**：默认 sidecar；GIL 不影响 Zio；import roots、sys.path、包安装由适配器/宿主管理，不混入 Zio 模块系统。
* **Go**：默认 sidecar；build 阶段固定工具链产出制品，runtime 只加载制品；`c-shared` 仅作可信可选。
* 三者都实现同一协议与值矩阵；能力差异（Python 任意精度、Go uint64、Rust panic）在适配器内显式处理。

## 9. 自举与 inline

* 自举替换 reader/evaluator/compiler，不替换宿主运行时；Zio 编译器把 `inline`/`engine/*` 编译为引擎库调用，引擎库落到 host primitive。
* Bootstrap Rust 与自举 Zio 使用同一协议、同一值矩阵；验收用同一程序跑 AST／元循环／显式 VM／编译产物。
* `:phase :build` 在编译期调用适配器，产物是内容寻址的外语制品 + 引擎需求，随 bundle 携带；`:phase :run` 才需要运行时引擎。
* 外部源码使用 `#tag[=[...]=]` 读取宏，产出携带 tag/原文/span 的外部源码节点，不经过 Zio 转义或插值；`inline` 只接受该节点，普通字符串需显式转换。语法与错误/工具规则见上层规格 §7.3。
* 编译目标（browser/WASI）没有的适配器在 build/load 阶段拒绝；不静默降级到解释器。

## 10. 能力、安全与版本

* 新增 `ForeignEngine` 能力位 + engine id/profile 白名单；文件、网络、进程授权仍独立。
* 导入适配器库不授予任何外语或宿主权限；engine 启动本身是能力。
* 不可信代码：进程隔离、输出上限、时间/内存限额、进程组 kill；崩溃可归因，不 poison 无关会话。
* 协议/适配器/引擎/制品版本不匹配时拒绝；引擎 pack 带 hash、许可证、target。
* Rust 进程内只用于可信代码；Rust ABI 不构成沙箱。

## 11. 验证矩阵

| 用例 | 覆盖 |
|---|---|
| 值矩阵 | nil/undefined、i64/bigint 边界、NaN/Inf、UTF-8、bytes、map 键 |
| 句柄 | identity、跨 instance 拒绝、release 后调用失败、泄漏统计 |
| 回调 | 同步回调、异步 poll、release 后不回调 |
| 错误 | 外语 span + Zio span、类型化错误、不允许字符串兜底 |
| 取消/限额 | 运行中 cancel、timeout、进程组 kill、输出截断 |
| Profile 差异 | browser 无 Node API；node 无 DOM；QuickJS 无 npm；未支持显式拒绝 |
| TS | 转译、source map、语法错误位置、无系统 tsc |
| 自举一致性 | AST/元循环/VM/编译产物同一结果 |
| 版本 | 协议/引擎/target 不匹配拒绝 |

每个适配器声明支持子集；测试必须覆盖“未支持即拒绝”，不能用跳过代表通过。

## 12. 非目标

* 任意外语内存快照、跨引擎对象图、透明 GC 共享。
* 通过 Zio `require` 直接调用 npm/PyPI/Go module 安装器。
* 不可信代码的进程内执行、Rust ABI 沙箱。
* 所有语言同时交付；按协议冻结后逐适配器验收。

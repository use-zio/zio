# Zio 语言哲学

> 阅读定位：本文是语言哲学的历史设计阐述，保留原文及当时的实现背景，不是语言规范或现行进度表。语言定义见[设计文档](../docs/README.md)，语法用法见[语言手册](../book/README.md)，实现工作以[计划](../plan/README.md)为准。文中的旧机制、示意 API 和验收描述不能作为今日可运行承诺。

> Version 1.2 — 语义独立、自举与运行时镜像（2026-10-11）
>
> Zio 是语义独立的通用 Lisp；Rust 是引导与机制层，不是永久语言语义。
> 当前源码、L00–L02 语义与首轮便携工具链自举验收、历史实跑和规划目标分别记录；镜像和完整发行仍需独立验收。
> 权威目标见[语言与工具链规格](../plan/history/specs/2026-10-11-zio-language-toolchain-design.md)，
> 当前执行顺序见[主计划](../plan/history/plans/2026-10-11-zio-language-toolchain.md)。

---

## 1 本质定义

### 1.1 Zio 是什么？

Zio 是一门以同像性（homoiconicity）为基石的通用 Lisp 语言。代码即数据，数据即代码。宏在语法域变换程序，eval 在运行时域执行程序。两个域通过 Sexp ↔ Value 转换桥接。

当前可检查的实现基础包括 Rust Reader、AST eval/apply、宏、标准库与
Experimental ZOS 子集，以及 `langs/core/src/bytecode.rs` 的字节码运行时、
`langs/core/assets/compiler/compiler.zio` 的 Zio 编译器和 `langs/core/tests/self_hosting.rs`
的自举对照测试。源码存在不等于本轮实跑验收，也不等于完整目标语义已经自举。

四层目录保持 `langs/`、`libs/`、`contribs/`、`apps/`：语言与工具链在
`langs/`，Zio 库在 `libs/`，可信宿主与外部引擎适配在 `contribs/`，站点在
`apps/site/`。Numa 持计算，Rill 持 CLI 组合，Loom 持 harness 组合；
短名不等于已注册包 ID。Groiz 是独立项目（[use-zio/groiz](https://github.com/use-zio/groiz)），
不在本仓库，也不是语言完整发行的必需组成。
目录与现状见[架构](../docs/zio-architecture.md)，历史切换证据见
[目录计划](../plan/history/plans/2026-10-07-language-first-layout.md)。

### 1.2 核心命题

同像性是 Zio 的根。一切特性由此推导：

```text
同像性 → 宏系统 → 用户拥有与语言实现者相同的扩展能力
       → 代码可被程序读取、变换、生成
       → eval/apply 执行显式程序逻辑
       → 可编码 agent 逻辑需要另外装配模型、工具、权限与会话
```

Zio 语言与生态的规划分解（不是当前组件清单）：

```text
Zio 语言 = AST / bytecode 执行基础 + 核心 Experimental ZOS 子集
         + 显式 Zio 元循环 reader / evaluator / expand + 自举分析 / 编译器目标
         + 运行时镜像、bin / WASM 导出与完整开发发行目标
官方 Zio 库 = Numa（计算） / Rill（CLI 组合） / Loom（Agent harness）
独立应用 = Groiz（独立项目，消费语言与库）
依赖方向 = 库与应用 → 语言；语言核心不反向依赖库或应用
```


---

## 2 设计定理

### 定理 1: 所有 mutable 状态必须显式

**推论**：可变语言状态与宿主能力必须有显式归属和生命周期。当前
`EvalContext` 与 `EvalEngine` 是 Rust 实现接口，不是未来 Zio 语义必须依附的合同。

**状态**：当前实现与限制见[架构](../docs/zio-architecture.md)及[特性矩阵](../plan/feature-matrix.md)；
显式元循环求值器与后续镜像必须维持隔离和能力显式授权，不能靠隐藏全局状态恢复。

**原理**: 隐藏的可变状态是测试、嵌入、并发的最大敌人。显式状态使系统可隔离、可 mock、可缩放。

### 定理 2: 语言先行，库与应用用 Zio 实现

**推论**：不能把 Zio 固定为 Rust 业务的配置或编排层。领域算法、策略与应用业务首先用 Zio 表达；缺少能力时补齐可被其他程序复用的语言原语或库。

**原理**：Rust 是当前引导运行时与必要宿主边界的实现语言，不是领域业务必须落入的层。原生实现仅承担语言执行、系统能力、可信隔离与有实测需求的计算原语；不添加 Groiz 专用特殊形式来替代 Zio 应用实现。

### 定理 3: 宏是用户扩展 eval 的方式

**推论**：可由已有语义组合的新语法优先用宏实现；宏不能凭空创造求值顺序、
词法绑定、控制转移或宿主能力。建立这些基础语义仍需要最小原语与特殊形式。

**原理**：同像性让用户扩展语法和组合语义，而非保证任何特殊形式均能被宏替代。
DSL 无需修改核心；核心语义扩展仍须规格与两种执行路径的行为对照。

### 定理 4: 核心收敛，库与应用独立

**推论**：核心收敛职责，但不移除 ZOS。Numa 承担计算，Rill 承担命令行
应用组织，Loom 承担模型与工具会话；学习目标、独立评价和发布治理属于
Groiz。三库独立演进，公共能力有真实复用需求才抽取，不先建设通用框架。

**原理**：稳定的语言语义与可独立演进的产品策略分开。Groiz 可以在内部
采用库结构，但第一身份是独立应用，不是“通用学习库 + 可选产品壳”。

### 定理 5: 协议比实现重要

**推论**：语言层的值、求值、对象与模块语义是长期合同；`EvalEngine` 等 Rust
trait 是当前机制层接口，可以随引导实现演进。ZOS 的 MOP 是语言级扩展方向，
其完整语义不能由当前 trait 的形状代替。

**原理**：实现可以替换，但语言行为必须有显式版本、迁移和对照验收；
尚未发布的接口不作永久冻结承诺。

---

## 3 设计原则

### 3.1 最小（Minimal）
核心保持尽可能小。ZOS 只提供运行时最基本的能力——Object、Class、Generic Function、Method、Package、Condition。任何领域能力都不进入 Core。

### 3.2 正交（Orthogonal）
各模块互相独立。Class 不依赖 Entity。Generic Function 不依赖 Database。MOP 不依赖 Graph。正交性确保每个概念可以独立理解和测试。

### 3.3 可扩展（Extensible）
任何高级能力通过以下途径构建：

```
Reader Macro → 语法级扩展
Macro        → 语义级扩展
MOP          → 运行时级扩展
Library      → 模块级扩展
```

四个扩展点形成**递进系统**：从最轻量的 Reader Macro 到最重量级的 MOP。

### 3.4 运行时优先（Runtime First）
ZOS 描述的是**运行时对象**，不是语言语法。当前 Reader、Macro、AST
evaluator、Zio 元循环第三执行面与字节码运行时提供执行基础；完整 MOP、编译器自举、运行时镜像
及优化 ZIR/JIT 按各自合同演进，不因编译器源码存在而视为全部完成。

### 3.5 机制而非策略（Mechanism over Policy）
ZOS 只提供机制，不提供策略。Multiple Dispatch 是机制；Protocol 是策略。Immutable Entity、Datomic、AI Runtime 都是策略——全部通过宏 + MOP 构建。

---

## 4 核心特性

Zio 的核心特性构成一个自洽的整体，不是其他语言特性的组合：

| 特性 | 归属 | 当前与目标边界 |
|------|------|----------------|
| **同像性** | 核心语言 | 代码可读取、变换与生成；不等于安全或神经模型透明 |
| **AMOP / MOP** | 核心 ZOS | 统一对象方向保留；完整 MOP 为 Planned |
| **Generic Function / 多分派** | 核心 ZOS | 当前子集 Experimental；更广语义按规范逐项验收 |
| **Condition / Restart、Package** | 核心 ZOS | 现有子集与完整规范分开，见特性矩阵 |
| **宏** | 核心语言 | 当前 `defmacro`；完整卫生宏为 Planned |
| **尾调用优化** | 核心语言 | 普通函数 trampoline 与 `loop/recur` 已实现 |
| **持久化数据结构** | 核心值与库 | 当前 `im` 集合；完整扩展集合库另行验收 |
| **Rust 嵌入** | 宿主 | 可嵌入；不作零分配或零开销保证 |


### 4.1 规划中的扩展库

扩展的归属按职责决定，不要求所有性能或协议代码都写成宏/MOP：

| 能力 | 起点与落点 | 状态 |
|---|---|---|
| Numa：数值数组/矩阵/向量与后端接口 | 复用 `libs/numa/vector.zio` 的计算边界；连续 typed array 与公共计算接口按需求扩展，不持训练或发布治理 | 当前组件 Experimental；Numa Planned |
| Rill：CLI 应用组织 | `libs/rill/cli.zio` 已有参数、子命令与帮助解析组件；终端 I/O、退出状态和独立发行按实际合同验收 | 现有组件；独立发行 Planned，本轮未实跑 |
| Loom 与 Groiz | Loom 持通用 harness 组合；Groiz 持应用策略、学习与发布治理，不进入语言发行必需依赖 | 现有组件与目标分开，见特性矩阵 |
| Datalog / Entity / Protocol / 集合 | 保留已有数据表达与占位模块；领域执行不因能加载文件而成立 | 各项状态见特性矩阵 |

### 4.2 元循环求值器与编译器自举

目标是用 **Zio 编写 reader、求值器、展开器、分析器和编译器**；Rust Reader
是当前引导基础，Rust 长期保留值/内存、执行后端、可信宿主及必要性能机制。
元循环求值器与自举编译器
是相关但不同的交付：前者用 Zio 表达 eval/apply，后者由编译器产物编译自身。
L02 已验收完整 Zio 前端在 fresh context 编译自身，Stage 1/2/3 规范制品字节相同，
并执行已知答案；Rust 引导与执行机制保留。Zio 编写 LSP、编辑器或 Groiz 是应用自托管，
不代替这两项验收，也不把便携字节码固定点泛化为镜像或完整发行。

### 4.3 运行时镜像与四类产物

第二条主线是保存并恢复已建立的运行时环境，而非只序列化 AST 或编译模块。
镜像必须保留对象身份、共享引用、循环、闭包捕获与所需代码/模块绑定；
文件、连接、线程及外部引擎句柄不能直接搬运，必须显式声明重建方式，否则拒绝
保存/恢复。恢复不继承原宿主权限，必须重新授予。

以源码为输入，规划产物分为 **完整开发发行版、编译模块（便携字节码）、
运行时镜像、应用产物** 四类。应用产物的子类型是 native bin、
WASM-browser 和 WASM-WASI，不把 bin/WASM 拆成两个顶层类别。
首轮 bin 是 bytecode/初始镜像 + runtime 的打包，不是机器码 AOT；
浏览器 WASM 与 WASI 分别声明能力和验收。模块制品不等于镜像。
同 runtime/格式版本的 portable 镜像子集要求跨 native/browser/WASI 恢复；
含平台资源的镜像仅在匹配 profile 与恢复器下恢复，否则拒绝。全部格式与边界见
[新规格](../plan/history/specs/2026-10-11-zio-language-toolchain-design.md)。

### 4.4 外部语言与完整发行

解释型与编译型外部语言通过引擎库接入。`inline` 是外语代码入口，不是所有
引擎都必须执行的 `eval`：解释引擎可以执行代码，编译引擎可以产生模块或制品，
各自声明值转换、生命周期、能力与错误合同，不能把外语语义变成 Zio 核心语义。
当前原生 CLI 已装配 QuickJS（J00），浏览器 bridge 是另一宿主入口；
Node/TypeScript、Python/Go、Rust 适配器和通用 inline 仍未交付，不能把
某一 profile 的实跑当作通用引擎已完成。

完整开发发行目标一次配齐解释器、编译器、LSP、语法/编辑器资源、WASM 与文档，
不是让用户逐个补装才能获得完整工具链。最小应用产物可裁剪开发工具与未使用
引擎；Groiz 不随语言发行强制装配。执行依赖与验收以
[主计划](../plan/history/plans/2026-10-11-zio-language-toolchain.md)为准。
---

## 5 什么是 ZOS

ZOS（Zio Object System）是 Zio 的统一运行时对象模型。它不是传统 OOP 中的「对象系统」，而是一个**运行时对象协议**——定义了对象如何存在、类型如何组织、行为如何分派、运行时如何扩展。

详细的 ZOS 规范在 [zos-spec.md](../docs/zos-spec.md)。

### ZOS 的职责

- 定义运行时对象模型（Object / Type / Class / Slot）
- 定义行为系统（Generic Function / Method / 多分派）
- 提供 Meta Object Protocol（MOP）
- 提供统一运行时反射
- 管理符号（Package）
- 提供错误恢复（Condition System）

### ZOS 不负责

- 数据持久化（→ 库: `zio-persistent`）
- Entity 模型（→ 库: `zio-entity`）
- Protocol 系统（→ 库: `zio-protocol`）
- Datalog 查询（→ 库: `zio-datalog`）
- Agent / AI Runtime（→ 库: `zio-agent`）
- Actor / 并发模型（→ 库: `zio-actor`）
- Graph / 图分析（→ 库: `zio-graph`）

这些是职责名称，不是全部已实现的库名。AI/harness 与独立 Groiz 应用
可复用 ZOS，但会话、训练、持久化和发布规则不属于对象语义。

---

## 6 架构分层

```text
当前：zio-cli / loom native adapter / zio-lsp
                  ↓
      Zio 标准库与领域组件（libs/：std、numa、rill、loom、learning、interop）
                  ↓
      zio-core：AST eval/apply、宏、核心值、Experimental ZOS 子集

目标：独立 Groiz 应用（独立仓库）、其他 CLI / 嵌入 / 工具链入口
                  ↓
      计算 / CLI 组织 / harness（模型、工具、ACP）公共基础设施
                  ↓
      Zio 标准库与自举工具链
                  ↓
      Zio + ZOS 核心、最小运行时与可信宿主边界
```

职责不等于必须新增 crate；运行时依赖方向见[架构总览](../docs/zio-architecture.md)。

---

## 7 基础示例

### 7.1 核心语言

```lisp
;; 基本算术
(+ 1 2 3)             ;; → 6

;; 函数定义 + 尾递归
(defn countdown [n]
  (if (zero? n)
    "done"
    (countdown (dec n))))

;; 宏
(defmacro unless [test body]
  (list 'if test nil body))

(unless false 42)     ;; → 42
```

### 7.2 ZOS 对象

```lisp
;; 定义类
(defclass point ()
  ((x :initarg :x :accessor point-x)
   (y :initarg :y :accessor point-y)))

;; 通用函数
(defgeneric draw (shape))

(defmethod draw ((p point))
  (println "Point at" (point-x p) (point-y p)))

(draw (make-instance 'point :x 10 :y 20))
```

### 7.3 规划中的扩展库

`persistent.zio`、`datalog.zio` 等文件存在不代表规划 API 均可用；
查询数据、集合基础操作、AI 宿主、数值合成与完整领域执行必须分开。
本页不把规划 API 写成可运行示例，具体入口和状态见[特性矩阵](../plan/feature-matrix.md)。

---

## 8 设计承诺

### 8.1 我们承诺

1. **显式合同演进**：公开语言语义和宿主接口改变时迁移全部消费者，记录不兼容变更，不作尚未发布协议永久冻结承诺
2. **核心保留 ZOS**：普通 Lisp 程序不必使用对象 API；对象语义仍属于核心，不拆成可选领域插件
3. **嵌入优先**：任何 Rust 程序都可以嵌入 Zio，无需异步运行时
4. **宏优先**：新语言特性首选宏方案，特殊形式为最后手段
5. **渐进用户**：从简单脚本到复杂系统编程，体验平滑
### 8.2 我们不承诺

1. 与其他 Lisp 方言的完全兼容（ZOS 是自己的对象模型，不是移植）
2. Java / JS / Python 的无条件生态兼容；外部生态通过引擎库与明确宿主边界接入，
   不等于拒绝 JS 生态，也不等于 native CLI 已有 JS
3. 无 GC 或零开销性能担保；当前 Arc + im 机制不决定未来镜像/循环对象的内存方案
4. 通过首轮 bin 导出获得机器码 AOT 或原生性能；字节码执行已存在，
   优化 ZIR/JIT 和机器码后端须独立验收

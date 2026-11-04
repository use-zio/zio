# Zio: A Modern Lisp for the Agent Era

> 2026-10-07 目录更新：本文教学代码与旧阶段/验收描述保留历史语境；源码链接和运行路径已映射到当前位置。现行目标是 `libs/` 的官方 Zio 库；通用 Rust transport/host adapter 在 `contribs/native/loom/`。当前归属见[架构](design/zio-architecture.md)与[批准目录计划](plans/2026-10-07-language-first-layout.md)。

> 系列 blog，边学边做。从零搭建一个可工作的 Lisp 方言，在 Rust 中实现。

---

## 总览

这个系列不是教程，是**设计笔记**。每个帖子围绕一个具体的架构决策展开——为什么这样选、代价是什么、代码长什么样。

早期四篇保留解释器的设计过程与示意代码，不是当前 API、性能结果或阶段完成清单；后续补充篇分别标注当前事实和规划机制。

## 语言生态补充（2026-10-15）

面向不熟悉编译原理的读者，先读第一篇，再读 AI 交互设计。以下是仓库文章，未宣称对外发布或验证其中所有示例。

| 文章 | 主要问题 |
| --- | --- |
| [读懂 Zio 的执行过程：编译器、VM、GC](../../blog/05-compiler-vm-gc.md) | 从闭包小程序解释 AST、字节码、调用帧、引用环、roots、自举，以及暂停恢复为何涉及它们 |
| [让 Agent 进入语言运行时](../../blog/06-restarts-help-harness-mcp.md) | condition/restart 与 catch 的区别；help/结构化查询、实验 harness 和解释器 MCP 服务如何协作 |
| [restart 之后还需要什么](../../blog/07-continuous-evolution.md) | 持续运行、自改代码、训练模型和组装脚手架，为何还需要持久任务、联合版本与采用策略 |
| [多个 Groiz 怎样形成群体](../../blog/08-collective-intelligence.md) | 独立实例、分工委派、有证据的讨论、预算与经验交换，怎样形成可检验的协作收益 |

当前设计见[AI 交互规格草案](design/ai-language-interaction.md)。早期计划中的 condition 主题仍保留历史编号；新补充篇已把最小 restart 作为早期方向，不能据此认定运行时已经实现。

```
zio/
├── langs/core/           ← Lisp 运行时核心
│   └── src/
│       ├── sexp.rs         # 01: 代码即数据
│       ├── value.rs        # 02: 运行时值
│       ├── eval.rs         # 03: eval/apply
│       ├── context.rs      # 04: 显式状态
│       ├── special/        # 05: 特殊形式
│       ├── macros.rs       # 06: 宏系统
│       ├── builtins/      # 07: 内置函数（按域分模块）
│       ├── env.rs          # 08: 词法环境
│       ├── zos/            # 11: ZOS 对象系统
│       │   ├── class.rs
│       │   ├── gf.rs
│       │   └── method.rs
│       └── reader/         # 09: 词法分析与解析
├── langs/cli/            ← zio-cli 可执行入口
├── libs/                  ← 官方 Zio 库（Numa / Rill / Loom）
├── contribs/native/loom/  ← 通用 Rust transport/host adapter
└── apps/site/             ← 语言介绍、文档、WASM playground
```

## 当前基线与实施导航

- [语言架构](design/zio-architecture.md)、[ADR-019](design/adrs.md#adr-019-groiz-独立应用与同像性逻辑演化)。
- ZOS 留在语言核心；展开/分析/编译**首阶段自举已验收**（L02，2026-10-11，Stage 1/2/3 字节级定点，见[特性矩阵](../feature-matrix.md)）；多级自举、编辑器/APP 开发分开验收，Rust 收敛为最小运行时、宿主与性能原语。
- Numa（连续数值数组/矩阵/向量与后端接口）、Rill（参数/子命令/帮助、命令组合、终端 I/O 与退出状态，不承担语言求值）、Loom（模型/工具/会话/预算/取消/provider/ACP）是按需安装、独立版本发布的官方库，不是语言内置特性；Groiz 是独立项目（use-zio/groiz），不在本仓库，它消费语言与三库，持学习目标、实验、反馈、检查点、独立评价、人工批准、逻辑演化和 Web，核心无反向依赖。新增能力均 Planned，公共能力仅按真实复用抽取。
- 当前 `contribs/native/loom/` 是通用 Rust adapter，`zio-cli`/`langs/cli/` 是未来消费 Rill 的可执行宿主；历史代码与包命令不改名。正式短名不是已确认注册包 ID，未来规范目录和逻辑命名空间见[术语表](design/glossary.md)。
- ACP 是双向 Agent Client Protocol，Loom 的 Planned 顺序为 client/teacher adapter 后 server；普通语言 CLI 不要求 Loom。同像性支持表示和编辑，不保证模型透明、程序正确或 LLM 自述可信。


## 已发布

| # | 标题 | 对应代码 | 核心概念 |
|---|------|----------|----------|
| 01 | [你好，eval](../../blog/01-hello-eval.md) | `eval.rs`, `sexp.rs` | eval 循环, 同像性, S 表达式 → Value |
| 02 | [两个世界：Sexp 与 Value](../../blog/02-two-worlds.md) | `sexp.rs`, `value.rs` | ADR-001: 语法树 vs 运行时值, 宏的数据往返 |
| 03 | [显式状态：EvalEngine Trait](../../blog/03-explicit-state.md) | `context.rs`, `eval.rs` | ADR-002: 从 thread_local! 到 trait object |
| 11 | [ZOS：统一运行时对象模型（历史设计稿）](../../blog/04-zos-overview.md) | `zos/` | Object/Class/GF/Method/MOP 方向；旧阶段与数字不代表当前验收 |

## 计划中

| # | 标题 | 对应代码 | 核心概念 |
|---|------|----------|----------|
| 04 | 持久化数据结构 | `env.rs`, `value.rs` | ADR-003: im crate, 结构共享, 不可变性 |
| 05 | 特殊形式 | `special/` | 12 种特殊形式, TCO, loop/recur |
| 06 | 宏：代码写代码 | `macros.rs` | defmacro, 同像性, syntax-rules |
| 07 | 内置函数 | `builtins/` | NativeFn, engine 参数, IoHost |
| 08 | 词法环境与闭包 | `env.rs` | 词法作用域链, 闭包捕获 |
| 09 | 解析器 | `lexer.rs`, `reader.rs` | tokenize → parse, Span 位置, Reader macro |
| 10 | 模块系统与 REPL | `main.rs`, `module.rs` | 模块加载, 命名空间, 包管理器 |
| 12 | 条件系统 | `zos/condition.rs` | try/catch, restart, 错误恢复 |
| 13 | CLOS 多方法 | `zos/gf.rs` | 多分派, Method Combination, CPL |
| 14 | MOP：自省与元编程 | `zos/mop.rs` | 元类, 反射, 自定义分派 |
| 15 | 从 REPL 到语言 | — | 首阶段编译器自举已验收（L02）；多级自举与编辑器/LSP/APP（独立目标）仍 Planned |

## 主题串

除了按编号阅读，也可以用主题串浏览：

**架构决策线**：01 → 02 → 03 → 04

**语言实现线**：01 → 05 → 06 → 07 → 08

**ZOS 对象系统线**：11 → 12 → 13 → 14

**工具链线**：09 → 10 → 15

## 配套代码

```bash
# 跑全部测试
cd zio && cargo test

# 启动 REPL
cargo run -p zio-cli

# 查看完整架构文档
cat docs/zio-philosophy.md
cat docs/zos-spec.md
cat docs/zio-architecture.md
cat docs/eval-pipeline.md
cat docs/adrs.md
```

---

> 这是一个活系列——随着 Zio 从 v0.2 走向 v1.0，帖子会不断增加。

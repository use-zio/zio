# Zio 语言从零入门教程

> 2026-10-07 目录更新：本文教学代码与旧阶段/验收描述保留历史语境；源码链接和运行路径已映射到当前位置。现行目标是 `libs/` 的官方 Zio 库；通用 Rust transport/host adapter 在 `contribs/native/loom/`。当前归属见[架构](../docs/zio-architecture.md)与[批准目录计划](../docs/superpowers/plans/2026-10-07-language-first-layout.md)。

> 面向编程新手，从零开始理解 Zio：一门用 Rust 实现的现代 Lisp 语言。

## 致读者

本教程假设你：
- 有一点编程基础（学过任何一门语言的基本概念）
- **不要求** Rust 或 Lisp 经验
- 有好奇心，不怕读代码

各章保留解释器时代的机制讲解与实验；Rust 片段是教学摘录，不保证与当前 API 逐字一致，历史行数、测试数和阶段编号不是当前验收记录。运行前以源码和 [status](../docs/status.md) 为准；未实现目标标为 Planned。

## 当前架构入口

- [项目概览与目标边界](01-项目概览与哲学.md)：当前源树与目标职责的区别。
- [语言架构](../docs/zio-architecture.md)：ZOS 留在核心。首阶段编译器自举**已验收**（L02，2026-10-11：Zio 写的 reader/expander/evaluator + analyze/compiler，`self-build --verify` Stage 1/2/3 字节级定点；证据见[特性矩阵](../docs/feature-matrix.md)）；更完整的多级自举与 Zio 应用开发分别验收。
- 官方 Zio 库：Numa（计算）、Rill（CLI 组合）、Loom（Agent harness），按需安装、独立版本发布。

Groiz 的真实模型调用、隔离执行证据、反馈候选、独立评估和人工发布闭环仍是 Planned（独立项目 use-zio/groiz）；本教程的 REPL、宏与对象示例不代表该闭环已经交付。

三库按需安装、独立版本发布，不是 Zio 语言内置特性；Groiz 是独立项目（use-zio/groiz），
不在本仓库，消费语言与库，核心无反向依赖，三库新增能力仍为 Planned。当前 Rust `loom` adapter 位于 `contribs/native/loom/`，
`zio-cli` 是未来消费 Rill 的可执行宿主；教程代码、包名和命令不改名。
正式短名不指定注册包 ID，未来目录/逻辑命名空间见[术语表](../docs/glossary.md)，
边界以 [ADR-019](../docs/adrs.md#adr-019-groiz-独立应用与同像性逻辑演化) 为准。


## 课程地图

```
第一部分：预备知识
  01. ─ Zio 是什么？── 项目概览与设计哲学
  02. ─ 环境搭建 ── 从安装到跑起来

第二部分：Lisp 语言
  03. ─ Lisp 入门 ── S 表达式、求值、函数
  04. ─ Sexp 与 Value ── 代码域和运行时域

第三部分：实现原理
  05. ─ 词法分析与解析器 ── 从文本到语法树
  06. ─ Eval 循环与 Apply ── 解释器的灵魂
  07. ─ 环境链与作用域 ── 变量去哪里了
  08. ─ 特殊形式详解 ── if、def、fn 的秘密
  09. ─ 内置函数体系 ── 当 Lisp 遇见 Rust

第四部分：高级特性
  10. ─ 宏系统 ── 写代码的代码
  11. ─ ZOS 对象系统 ── 运行时对象模型
  12. ─ 模块系统与包管理 ── 组织代码
  13. ─ REPL 与 CLI ── 交互式编程环境

第五部分：工程实践
  14. ─ 测试与基准 ── 如何保证正确性
  15. ─ 架构决策 ── 为什么这样设计
```

## 如何阅读

每章结构相同：

```
[[概念讲解]]  →  [[看见代码]]  →  [[动手实验]]  →  [[回顾思考]]
```

- **概念讲解**：用最朴素的语言说明「这是什么」
- **看见代码**：打开项目中的对应文件，讲解关键代码段
- **动手实验**：运行示例，修改参数，观察输出变化
- **回顾思考**：总结和延伸问题

## 配套资源

| 资源 | 位置 | 用途 |
|------|------|------|
| 项目源码 | `langs/core/src/` | 所有核心实现 |
| 架构文档 | `docs/zio-architecture.md` | 系统架构总览 |
| 哲学文档 | `docs/zio-philosophy.md` | 设计原则 |
| eval 管线 | `docs/eval-pipeline.md` | 求值流程详解 |
| ZOS 规范 | `docs/zos-spec.md` | 对象系统规范 |
| 架构决策 | `docs/adrs.md` | 每个决策的来龙去脉 |
| 系列博文 | `blog/` | 设计笔记 |

## 开始

```bash
cd zio
cargo run -p zio-cli
```

看到 REPL 提示符 `zio>`，输入你的第一个 Zio 表达式：

```lisp
(+ 1 2 3)
```

恭喜——你已经运行了 Zio！

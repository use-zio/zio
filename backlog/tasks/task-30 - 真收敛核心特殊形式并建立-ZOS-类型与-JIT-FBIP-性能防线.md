---
id: TASK-30
title: 真收敛核心特殊形式并建立 ZOS、渐进类型与 JIT/FBIP 性能防线
status: In Progress
assignee: []
created_date: '2026-12-22T02:02:00Z'
labels:
  - architecture
  - performance
  - zos
  - convergence
dependencies:
  - TASK-27
  - TASK-28
  - TASK-29
references:
  - docs/design/adrs.org
  - docs/design/zio-architecture.org
  - docs/design/spec/04-evaluation.org
  - docs/design/spec/07-control.org
  - docs/design/spec/09-objects-zos.org
  - docs/design/spec/12-stdlib.org
  - docs/plan/special-forms-migration.md
  - langs/core/src/special/mod.rs
  - langs/core/assets/std/core.zio
  - langs/core/assets/compiler/compiler.zio
priority: medium
type: task
ordinal: 300
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
解决语法设计在长期演化、抽象统一与高性能 VM/JIT 落地上的五个深层结构张力：

1. **消除 17 个 `%` 内部特殊形式后门并分层核心语法**：
   - 盘点 `langs/core/src/special/mod.rs` 的 `internal_primitive_handler`（`%try`/`%with-handlers`/`%restart-case`/`%unwind-protect`/`%defun`/`%defclass`/`%defgeneric`/`%defmethod`/`%update-class`/`%define-layer` 等）与 `core.zio` 透传宏，将控制流组真收敛至效应内核原语，将对象/元对象定义组收敛至受控普通函数/MOP 原语。
   - 在规范中明确区分「文件头声明文法（`module`/`require`/`export`/`reexport`）」与「表达式求值核心特殊形式」，避免名实不符。
2. **统一 `defprotocol`（ADR-012）与 ZOS `defgeneric`（ADR-011）抽象**：
   - 避免两套平行多态分派引擎：将 `defprotocol` 明确锚定为基于 `defgeneric` 的命名契约集合，澄清其与 `defmethod`、方法组合、`Layer` 与 `explain-dispatch` 的交互。
   - 在 ADR-012 渐进类型语法中预留参数化多态（类型变量 / `Forall`）与多分支 `ftype` 交集签名形态，确保后续为标准库高阶函数标注类型时不破坏语法。
3. **面向 JIT / FBIP / 效应快路径的语法与编译器防线**：
   - **FBIP 可触发保障**：在编译器分析阶段落地变量最后一次使用（last-use）`MoveLocal` 语义，避免栈槽/环境帧残留额外 `Arc` 引用导致 `conj`/`assoc`/`update` 的唯一所有权原地复用（ADR-003）在真实热循环中退化失效。
   - **封闭类直构**：为 `#{SealedClass :k v}` 建立编译期静态偏移直构路径，跳过运行期 `make-instance` 关键字扫描。
   - **Tier 0 尾恢复保护**：明确规定 `handler` 子句内局部 `resume` 绑定的词法受保护规则（防遮蔽或显式标注降级），确保尾恢复零捕获快路径可静态判定。
   - **封闭模块直跳 vs 热重载分界**：在编译产物契约中区分正式封闭模块函数（静态直连零 epoch 守卫）与开发热重载模式。
   - **精确除法热路径防护**：补充 `floor-div` 与 `quot` 习惯约定，并评估为小整数分子/分母 `Rational` 提供紧凑表示，减少 `(/ i64 i64)` 逃逸触发 `BigInt` 堆分配与打断 JIT 拆箱的代价。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 完成 `internal_primitive_handler` 17 个 `%` 内部特殊形式的逐项拆解与收敛路线落地（控制流全部真建在效应内核上），规范明确分离文件头文法与表达式核心特殊形式
- [ ] #2 `defprotocol` ↔ `defgeneric` 统一分派已落地（PR #111 / #103 已关闭）；待在 ADR-012 中补齐泛型类型变量与多分支 `ftype` 签名文法预留
- [ ] #3 编译器落地 last-use `MoveLocal`（附真实热循环 FBIP 原地复用命中基准证明）与 `#{SealedClass :k v}` 编译期直构快路径
- [ ] #4 规范明确 `handler` 子句 `resume` 词法保护边界、正式/开发模式模块函数重定义边界，以及整数商与 `Rational` 热路径性能指引
<!-- AC:END -->

---
name: zio
description: Zio 语言（Lisp 家族，Rust 实现）的随仓编码指南。写或改 Zio 代码、审查 langs/ libs/ contribs/ 变更、排查 ZIO-E* 诊断、设计模块/效应/ZOS/FFI 方案时使用。内容严格对齐 docs/design/adrs.org（ADR-001..026）、docs/design/spec/ 与 langs/core/src/error.rs 真实文案。
---

# Zio 随仓技能

## 权威来源（按此顺序读；缺一不写代码）

1. `docs/design/adrs.org` — 语义唯一裁决（ADR-001..026，全部"已采纳"）。决策状态 ≠ 实现状态。
2. `docs/design/spec/` — 长期语义合同：`01-notation.org`、`05-callables.org`、`07-control.org`、`09-objects-zos.org`、`11-errors.org`、`13-ffi-embed.org`。
3. `langs/core/src/error.rs` — 真实报错文案（`Display`）与 `diagnostic_code()` 码表。
4. `docs/plan/` — 只看实现/验证状态，**不**作语义依据；不凭源码存在或旧测试记录宣称完成。

冲突时：ADR 覆盖 spec，spec 覆盖源码现状。源码与 ADR 不符是待修缺陷，不是可模仿的写法——prelude `langs/core/assets/std/core.zio` 仍处于切换前形态，不要模仿它的参数表。

## 十条不变量（违反即错）

1. **严格 Lisp-2**（ADR-002）：头位依次查词法函数槽 → 模块函数槽 → 导入函数槽 → Prelude 函数槽，**永不回退值槽**。取函数值写 `#'name`；调用值槽里的可调用对象用 `(call f ...)` / `(apply f ...)`。`(map inc [1])` 报错，写 `(map #'inc [1])`。
2. **唯一主写法**（ADR-002）：具名函数只有 `defun`，匿名只有 `fn`；`let`（并行）/ `let*`（顺序）；序列 `do`；字段读 `(get m :k)`；所有参数表用圆括号 + `&optional` / `&rest` / `&key`。真值性只有 `nil` 与 `false` 为假。
3. **18 核心特殊形式冻结**：`quote if do let fn def set! function flet labels loop recur defmacro defsyntax module require export handler`。`handle`、`try`、`with-handlers`、`restart-case`、`unwind-protect` 都是宏。
4. **唯一 VM 权威面**（ADR-017）：一切走编译 → 字节码 VM；不给 AST/meta 面写特例；不以旧记录替代本轮验证。
5. **效应即控制流**（ADR-007）：`handler` 特殊形式 / `handle` 宏 / `perform` / 子句局部 `resume`；`try`、`with-handlers`、`restart-case`、`unwind-protect`、`generator/yield`、`await` 全建在效应内核上。尾位调用是 TCO；`recur` 只能在 `loop` 尾位。
6. **ZOS**（ADR-011）：`defgeneric` / `defmethod` 绑定函数槽；CLOS 左到右参数优先；类重定义只走 `update-class` 事务；`(:sealed true)` 禁继承、禁重定义、禁自定义元类。
7. **能力与绑定解耦**（ADR-009）：缺授权报 `capability denied`，**不是** `symbol not found`；`require` 不授予能力；库、宏、MOP 不得自行扩大 grants。
8. **FFI 四红线**（ADR-020、R-FFI-06..09）：显式能力授权、粗粒度数据、续体屏障、确定性释放。详见 `references/boundaries.md`。
9. **模块**（ADR-013）：可导入文件第一形式必须是字面 `(module a/b …)` 头；全 `/` 路径；默认私有、显式 `(export […])`；循环依赖拒绝。
10. **文档职责**：设计/动机 → `docs/design/`；用法/示例 → `docs/book/`；实现证据/进度 → `docs/plan/`。不混放。

## 工作流

- 动笔前：从 `references/patterns.md` 取标准写法；跨模块 / 包 / FFI / 宿主的改动再读 `references/boundaries.md`。
- 报错时：先查 `references/errors.md`（真实文案 → 根因 → 修复）；用 `zio check --json` / `zio test --json` 拿结构化 `code`。
- 大项目：按 `references/large-project.md` 四步走（定界 → 切片与合同 → 实现与定向验证 → 收口）。

## 交付前自检

- 快速门 `just check`；定向合同（`just test-contract`、`just test-org-syntax` 等）；需要时 `just test` / `just verify <profile>`。
- 语法示例逐块用 fresh CLI 实跑 stdout / 错误；性能结论只用 `--profile release`。
- 报告只写实际跑过的命令与结果；源码推断标 `[INFERENCE]`。
- 普通改动不改版本；版本只经 `tools/bump-version.sh` 在 release MR 中变更。

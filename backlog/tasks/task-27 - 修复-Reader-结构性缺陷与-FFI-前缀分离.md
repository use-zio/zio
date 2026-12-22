---
id: TASK-27
title: 修复 Reader 结构性缺陷：一等 Set/Map AST 节点、FFI `#!` 前缀分离与 `::` 阶段边界
status: Done
assignee: []
created_date: '2026-12-22T02:02:00Z'
labels:
  - syntax
  - reader
  - ffi
  - convergence
dependencies:
  - TASK-26
references:
  - docs/design/adrs.org
  - docs/design/spec/01-notation.org
  - docs/design/spec/02-values.org
  - docs/design/spec/10-modules.org
  - docs/design/spec/13-ffi-embed.org
  - langs/core/src/reader/lexer.rs
  - langs/core/src/reader/reader.rs
  - langs/core/assets/interpreter/reader.zio
  - langs/core/src/fmt.rs
priority: high
type: task
ordinal: 270
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
修复 Reader 层的四类根源性语法/词法缺陷，并将 FFI 外语语法与内置字面量 `#c` 彻底解耦：

1. **一等 `Sexp::Set` 与有序 `Sexp::Map` AST 节点**：
   - 废除 Reader 期将 `#(...)` 裸脱糖为 `(set ...)` 的做法：使其成为一等 `Sexp::Set` 节点，修复 `(read-string "#(1 2)")` 往返违反 `R-VAL-06`、`quote`/`case` 中 `'#(1 2)` 退化为 List，以及 `(prelude :none)` 或局部 `flet` 遮蔽 `set` 导致字面量被劫持的问题。
   - 废除 Reader 期将 `{...}` 直接插入 `im::HashMap` 的做法：`Sexp::Map` 改为有序键值对列表 `Vec<(Sexp, Sexp)>`，消除重复语法键（如 `{(next-id) :a (next-id) :b}`）被读取期静默吞并的缺陷，并确立映射字面量确定的从左到右求值次序。
   - 为 `#{Class :k v}` 建立卫生内部构造标记节点（不裸展开为可被遮蔽的 `make-instance`），同时保留 `quote` 数据可观察性。
2. **FFI / DSL 语法独立前缀 `#!` 与 `#c` 解耦（已定版入 ADR-001/006/020，待同步 `R-NOTA-11/14/15` 与实现）**：
   - 原始外语/DSL 块采用**自标定 + 可选自定义分隔符**文法：`#!<tag[:delim] (params)?>...<!tag[:delim]>#`（如 `#!<c> int x = 1; <!c>#`、`#!<js (a b)> return a + b; <!js>#`、`#!<js:end (a b)> ... <!js:end>#`）；`tag` 为 `[A-Za-z][A-Za-z0-9_-]*`，可选 `:delim` 为 `[A-Za-z0-9_-]+`（纯词法边界，不进入 AST 语义 `:tag`），可选 `(params)` 仅接受普通原子符号且位于 `>` 之前，产出不变仍为 `(%raw-block :tag params raw-text)`。
   - 外语模块说明符统一迁至 `#!<tag>"<name>"`（如 `#!js"lodash-es"`、`#!py"numpy"`、`#!c"sqlite3"`、`#!zig"foo"`），**取消 Reader 层 `js|py|c` 硬编码白名单**，产出不变仍为 `(%foreign-module :tag name)`；彻底消除 `#c` 在复数 `#C(a b)`/`#c(a b)`、外语模块与外语块之间的三重重载及跨括号前瞻。
   - 显式规定第 1 行第 1 列 `#!/...`（`#!` 后跟 `/` 或空白）为 Unix shebang，与 `#!<` 和 `#!<alpha>"` 100% 不相交。
   - 同步清理 `R-NOTA-12` 的上下文相关 `#js/name` 读法（不再在未启用 `package_refs` 时静默退化为普通符号，消除与 `R-NOTA-11` 的冲突），并补全 `R-NOTA-11` 白名单清单。
3. **`::` 命名空间关键字与 `.` / `/` 优先级边界**：
   - 拒绝空成员 `::alias/`（补齐 `reader.rs` 校验）；明确 `::kw` / `::alias/kw` 的展开阶段边界，禁止在求值期静默改写任意 `quote` 常量数据破坏 `quote` 公理。
   - 明确 `/` 模块限定名与 `.` 点链符号（`a.b.c`、`u/obj.prop`、`./util`、`../common`）的切分优先级，补齐正反例合同。
4. **全链路三端同步**：Rust `reader.rs` / `lexer.rs`、自举 `reader.zio` 与格式化器 `fmt.rs` 保持 100% 同步一致。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 形成 ADR 修订决定：已将 `#!<tag[:delim] (params)?>...<!tag[:delim]>#`、`#!<tag>"..."` 与第 1 行 `#!/` shebang 不相交规则冻结写入 `docs/design/adrs.org`（ADR-001/006/011/020）
- [ ] #2 同步更新 `docs/design/spec/01-notation.org`（R-NOTA-11/12/14/15）、`13-ffi-embed.org`（R-FFI-11/12）与 `docs/book/` 中的外语语法条款
- [ ] #3 `#(...)` 升为一等 `Sexp::Set`、`(read-string "#(1 2)")` 与 `#(1 2)` 满足 `=` 往返，且在 `(prelude :none)` 与局部 `(flet ((set ...)))` 下不被劫持
- [ ] #4 `{...}` 在 Reader 期保持有序键值对序列，重复语法表达式键全部按从左到右求值一次，不再被 `im::HashMap` 吞并
- [ ] #5 `lexer.rs`、`reader.rs`、`reader.zio` 与 `fmt.rs` 同步落地 `#!<tag[:delim] (params)?>...<!tag[:delim]>#`、`#!<tag>"..."`、`::alias/` 拒绝与 `.`/`/` 优先级合同，移除 `#c` 跨括号前瞻与 `js|py|c` 硬编码白名单
- [ ] #6 补齐双 reader 一致性、往返、卫生与 FFI 词法专项合同测试并通过 `just test-contract`
<!-- AC:END -->

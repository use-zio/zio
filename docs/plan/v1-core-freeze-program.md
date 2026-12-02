# Zio v1.0 核心语义冻结实施计划

> **权威裁决**：[ADR-087](../design/adrs.org#adr-087)（五段全文见 [adr-087-v1-core-freeze.org](../design/drafts/adr-087-v1-core-freeze.org)）
> **规范条款**：`R-VAL-11`、`R-EVAL-16`、`R-CALL-07`、`R-CTRL-08`、`R-MOD-13`、`R-ERR-08`、`R-FFI-11` 与 [packages.org](../design/packages.org)
> **制定日期**：2026-12-01（基线：`zio` @ `v0.7.5` `a077bd6`）

本文件记录将 Zio 从 `v0.7.5` 推进至 **v1.0 可用初版冻结语义** 的分阶段实施计划、源码改造面、先行的合同测试清单与阶段门。语言规范正文不写在此处；所有实现变更遵循 `AGENTS.md` 合同先行与五门验收纪律。

**发行版本待决**。当前工作区、CHANGELOG 与 npm 版本沿用 `0.7.5`。ADR-087 的语言语义里程碑为 `v1.0`。[发行流程](release.md)中的 `v0.1.0` 候选流程涉及版本回退，须先裁决首发口径，再执行对应发行演练。

---

## 一、总览与阶段依赖

```mermaid
flowchart LR
  P0["Phase 0（已完成）<br/>ADR-087 + 规范章冻结"] --> P1["Phase 1: 彻底 Lisp-2<br/>211 原生进 fns / defn 写 fns<br/>摘值槽回退 / 惰性 initform"]
  P1 --> P2["Phase 2: 统一控制流内核<br/>DynFrame 5→3 + 6 项 VM 补丁<br/>try·restart·with-handlers 全宏化"]
  P2 --> P3["Phase 3: / 路径与声明式模块<br/>淘汰 :a.b / 无冒号头 / 双槽导入<br/>::kw / 定义处宏卫生 / 退役 defpackage"]
  P3 --> P4["Phase 4: 工程包锁与外语模块<br/>lock schema 2 / 传递依赖·多主版本<br/>#js·#py·#c 模块 / . 链式机制宏"]
  P4 --> P5["Phase 5: 谓词·Shape 与内核瘦身<br/>eq?·=·== 收敛 / Object 身份修复<br/>cl Shape / 特殊形式 59→18"]
  P5 --> P6["Phase 6: 生态重写与发布<br/>重写 server / groiz / loom<br/>统一 monorepo 根 zio/"]
```

**总体执行铁律**：
1. **VM 唯一语义权威面**：所有阶段均以字节码编译器 + Rust VM 为 100% 语义权威；Stage-0 Rust AST 求值器仅维护自举前端（`reader/expand/analyze/compiler/core.zio`）所需最小子集；`evaluator.zio` 在 Phase 5 降级为参考库，不再阻塞核心迭代。
2. **合同先行（红 → 绿）**：每个 Phase 先立定向合同测试确认红灯，再改实现至全绿，并保持 self-build 字节相等。
3. **既有应用不阻断内核**：`apps/server`、`apps/groiz`、`apps/loom` 留到 Phase 6 按 v1.0 冻结语义统一重写。

---

## 二、分阶段实施清单

### Phase 0：裁决与规范冻结（已完成）
- **产出**：
  - [docs/design/drafts/adr-087-v1-core-freeze.org](../design/drafts/adr-087-v1-core-freeze.org)（完整五段式裁决）
  - [docs/design/adrs.org](../design/adrs.org#adr-087)（注册 ADR-087）
  - 修订 7 章规范与包设计：`spec/02`、`04`、`05`、`07`、`10`、`11`、`13` 及 `packages.org`
  - 本实施计划 `docs/plan/v1-core-freeze-program.md`

---

### Phase 1：彻底 Lisp-2 与参数表修复（预计 3–5 天）

**目标**：消除「1.5 层 Lisp-2」双槽脑裂，修复 CL 参数表急切求值与 `flet`/`labels` 槽位缺陷。

1. **命名空间彻底收口**：
   - 将 `langs/core/src/builtins/*.rs` 全部 **211 个原生函数**由 `env.set` 改为注册进 `Env.fns`（函数槽）；常量（如 `*stdout*`）保留在 `Env.data`（值槽）。
   - `defn`（`special/bindings.rs`、`compiler.zio`）改写函数槽（成为 `defun` 的真正同义词）；`defgeneric`（`special/zos_forms.rs`）改写函数槽。
   - 删除 `builtins/collections.rs`、`strings.rs` 中与 `core.zio` 重名异体的旧实现（`filter`、`str-join` 等）。
   - 摘除 `eval.rs`、`vm/engine.rs`、`compiler.zio` 中的**全部头位值槽回退与全局层豁免段**；头位未命中函数槽统一报类型化错误并给出 `funcall` 指引。
   - `core.zio` 线程宏 `->` / `->>` 新增 `(call f a…)` 步骤展开为 `(funcall f x a…)`。
2. **参数表与 `flet` 缺陷修复**：
   - `special/patterns.rs` 与 `compiler.zio` 中 `&optional` / `&key` 的 `initform` 改为按序**惰性求值**（生成条件分支而非 `(get %args i default)`），脱糖改用卫生内部原语 `%arg-ref` / `%key-ref`。
   - 修复 `compiler.zio` 中 `flet`/`labels` 遮蔽外层形参时的 `:owned` 集合泄漏（P0 #8），并统一禁止 `(set! f …)` 修改 `flet` 绑定。
3. **自举资产迁移**：
   - 扫描 `langs/core/assets/` 所有 HOF 参数位裸函数名，补齐 `#'`（如 `#'+`、`#'inc`）。
4. **合同测试（先行）**：
   - 新建 `langs/core/tests/lisp2_pure_contract.rs`：验证 `(let [list 42] (list 1 2))`、`(map #'+ …)` vs `(map + …)` 拒绝、`defn`/`defgeneric` 进函数槽、`-> (call f a)`、`filter`/`str-join` 单一实现。
   - 新建 `langs/core/tests/lambda_list_lazy_initform_contract.rs`：验证传入实参时不触发 `initform` 副作用、后序 `initform` 引用前序参数、外层遮蔽 `get`/`count` 不破坏脱糖。
5. **退出条件**：上述新合同 + 既有 `lisp2_contract` + `lisp2_strict_head_contract` 全绿；`self-build` 字节相等。

**Phase 1 本地验收**（Linux x86-64，基线 `5fcb5e3`）。core `contracts` 通过 1,028 项。两线程运行的峰值 RSS 约 1.66 GiB。取消继承的 `RUST_TEST_THREADS` 后，以默认并发重跑同一 workspace 合同二进制，1,028 项通过，峰值 RSS 约 5.75 GiB。workspace 在两线程下通过 1,516 项，Python 绑定通过 13 项。workspace 本轮复用先前 release profile 的 self-hosting 4/4 结果。该轮自举发生在堆生命周期修复前，三阶段归一化产物逐字节相等，长度均为 1,939,695 字节。完整 CI Clippy、格式、项目状态、重建 WASM、Node 加载、原生 CLI、LSP 和 MCP smoke 的退出码均为 0。

两次先前的 workspace 运行由内核终止，`contracts` 的匿名 RSS 分别达到 12.4 GiB 与 14.6 GiB。前端临时句柄现随调用释放，线程退出时继续回收在 sweep 中刚失去根的环。两条堆生命周期回归先分别复现残留 79 个活单元和线程退出后的存活对象，再随完整套件通过。在线项目未同步。

---

### Phase 2：统一控制流内核与 6 项 VM 补丁（预计 1–1.5 周）

**目标**：将 VM `DynFrame` 从 5 变体收敛为 3 变体（`EffectHandler` / `Extent` / `Fluid`），补齐 6 处底层缺口，使 `try/catch/finally`、`with-handlers`、`restart-case`、`unwind-protect`、`with-open`/`with-lock`、`block`/`return-from`、`generator`/`yield`、`await` 全部由宏与普通函数构建。

1. **6 项底层 VM 补丁（`langs/core/src/vm/engine.rs`、`compiler.zio`、`core.zio`）**：
   - **补丁 1（子句切出 handler 帧）**：`Instruction::Perform` 调用子句前将 `dyn_frames` 截断到 `handler_idx` 外侧，使子句内 re-perform 交给外层而非无限递归命中自身。
   - **补丁 2（错误即条件）**：非致命 `EvalError` 构造为 ZOS 条件类实例（`condition` ⊃ `error` ⊃ `type-error`/`arithmetic-error` ⊃ `division-by-zero`/`unhandled-effect`…；`:message` 纯文本无调试引号与行号，位置归 `:span`，载荷归 `:data`），经 `perform 'zio/error` 分发；对 `zio/error` 调用 `resume` 报类型化错误。保留静态无 `k` 的 pc 表异常快路径优化。
   - **补丁 3（`handle` 增 `:return` 子句）**：更新 `zc-handle`（`compiler.zio`）与 `EffectHandler` 支持可选 `(:return [v] …)` 正常返回变换。
   - **补丁 4（`perform` 函数化 + `discard` + `%handler-for`）**：将 `perform` 降为普通内置函数支持运行时动态 op；新增 `(resume k v)`、`(discard k)`（立即触发截获栈段清理）与 `(%handler-for op)`（反射动态处理器）。
   - **补丁 5（可配置 `Extent` + `Fluid` 帧）**：合并 `Wind` 与 `UnwindProtect` 为 `DynFrame::Extent { id, before, after, policy, discharged, owner }`，暴露 `(%with-extent {:policy :replay|:once-allow|:once-forbid :before … :after …} thunk)`；新增 `DynFrame::Fluid` 支撑 `defvar`/`defparameter` + `binding`，随续体捕获恢复；实现线性引用计数（rc=1）栈段原地复用优化。
   - **补丁 6（高阶函数字节码化）**：将 `map`、`reduce` 从 `builtins/collections.rs` 迁入 `core.zio` 字节码实现，消除 `ADR-043 S1` 原生回调边界阻断。
2. **上层控制流全宏化（`langs/core/assets/std/core.zio`）**：
   - 用宏重写 `try`/`catch`/`finally`（正序匹配、按 ZOS 类层级判断、移除 `*error*`、退役 `error!`）、`with-handlers`、`restart-case`、`unwind-protect`、`dynamic-wind`、`with-open`/`with-lock`（默认 `:policy :once-forbid`，支持透传覆盖）、`block`/`return-from`、`generator`/`yield`、`await`。
   - 从 VM `DynFrame` 中移除旧 `WithHandlers` 与 `RestartCase` 变体。
3. **合同测试（先行）**：
   - `effect_kernel_v1_contract.rs`：子句 re-perform 穿透外层、`:return` 变换、动态 `perform`、multi-shot 线性快路径与多调用等价、高阶 `map`/`reduce` 内 `yield`/`choose`。
   - `extent_policy_contract.rs`：`:replay` / `:once-allow` / `:once-forbid` 三策略 × 正常退出 / 异常 / `discard` / multi-shot 重入矩阵；`Fluid` 动态变量跨续体重入与 Fiber 继承。
   - `control_macros_contract.rs`：`try/catch` 正序匹配 + ZOS 自定义错误子类 + 纯文本 `:message`；`with-handlers` 信号点执行与拒绝穿透；`restart-case` + `find-restart` + `invoke-restart`；`block`/`return-from`；`generator`/`yield`；`collect-all`/`choose`。
4. **退出条件**：3 套新合同 + 既有 `continuation_contract` / `continuation_barrier_contract` / `termination_priority_contract` 全绿；`self-build` 字节相等；Criterion 锚点基准无异常退化（±2% 门或有归因记录）。

**已验证的阶段内进度**。`catch` 现按书写顺序选择首个匹配子句。`control_macros_contract.rs` 在修复前观察到 AST、元解释器和 VM 均选择后写子句。修复后，正序合同及类别、嵌套 handler、condition/restart 与 VM 清理合同共 36 项通过。统一动态帧、结构化条件和控制流宏化仍待推进。

---

### Phase 3：全 `/` 路径与声明式模块系统（预计 1 周）

**目标**：统一包/模块/成员为 `/` 路径，落实声明式无冒号模块头、双槽导入导出、遮蔽规则与定义处宏卫生，退役 `defpackage`。

1. **全 `/` 路径与限定名解析**：
   - `module.rs` / `special/module_forms.rs` / `bootstrap.rs`：模块名改为 `/` 分段符号（`zio/rill/cli` 直观映射 `zio/rill/cli.zio`），淘汰点分 `:a.b`。
   - 表达式位置限定名按最后一个 `/` 切出成员（单 `/` 为除法，`m//` 为模块 `m` 的 `/`）；仅解析本文件已 `require` 的别名或完整模块路径，移除 `resolve_qualified` 绕过 `require` 直读全局表的后门。
   - 支持同包相对路径 `./util`、`../common`（越出包根或用于内联模块时报类型化错误）与包根锚定 `self/config`。
2. **声明式无冒号模块头与双槽导入**：
   - 支持 `(module M (edition 1) (shape …) (require …) (shadow […]) (export […]) (reexport …))` 纯字面量静态解析；补齐 VM 对内联 `module` 的 `[:module]` 指令执行（闭合 `ADR-083` 挂账）。
   - 修复 `require`：`:as` 绝不导入裸名；`:refer :all` 须显式声明，支持 `:exclude` / `:rename`；`env.set_imported` 区分函数槽/值槽/宏槽分别安装。
   - 落地遮蔽优先级（词法 > 模块顶层 [遮蔽 prelude 未列 `shadow` 给警告，与显式导入冲突报错] > 显式 `:refer` > Shape > prelude）与 `::kw` / `::alias/kw` 读取器支持。
   - 同名模块重注册门控至开发模式（REPL / `--watch`），正式运行报错。
3. **定义处宏卫生与退役 `defpackage`**：
   - `hygiene.rs` & `expand.zio`：补齐模板自由标识符按定义模块解析，修复 `flet`/`labels`/`handle`/`defmethod` 绑定分析漏项与 `expand.zio:418` 返回类型 bug；封装 `core--*` 辅助函数，不再泄漏至全局环境。
   - 移出 `defpackage` / `in-package` 及 11 个 `package-*` 原生函数。
4. **合同测试（先行）**：
   - `module_v1_contract.rs`：全 `/` 路径、相对路径与 `self/`、`:as` 零污染、双槽导入导出、限定名封装、遮蔽与冲突诊断、`::kw`、内联模块 VM 等价、正式模式重注册拒绝。
   - `hygiene_defsite_contract.rs`：跨模块导出 `defsyntax` 宏引用私有辅助函数、调用方局部遮蔽 `not`/`list` 不劫持宏展开。
5. **退出条件**：新合同全绿，全仓自举资产与 `libs/` 迁至 `/` 路径模块头并通过 `self-build`。

---

### Phase 4：工程级包锁定与外语模块（FFI）（预计 1–1.5 周）

**目标**：落地 `zio.lock` schema 2（传递依赖、多主版本共存、`edition`、`:foreign`）以及 `#js`/`#py`/`#c` 外语模块与 `.` 链式机制宏。

1. **包解析与 `zio.lock` schema 2（`langs/cli/src/pkg.rs`、`langs/core/src/module.rs`）**：
   - 实现按包作用域解析传递依赖、依赖重命名 `{:http {:package "vendor/http" :version "^2"}}`、同包同主版本收敛与多主版本共存（`@2` 显式消歧）、模块唯一身份 `(包名, 主版本, sha256, 模块路径)`、`edition` 校验。
   - 升级 `zio.lock` 至 schema 2（增 `:deps`、`:edition`、`:foreign`），同步更新 `zio install --frozen` / `--offline` / `zio verify`。
2. **外语模块一等接入与 `.` 链式机制宏**：
   - `reader/reader.rs`：支持 `#js"..."`、`#py"..."`、`#c"..."` 外语模块说明符（保留 `#js/name` 简写）。
   - 模块装载器支持单槽外语模块（须 `:as`，禁止 `:refer :all`），按 target（wasm ESM / native QuickJS / WASI 构建期拒绝 browser-only）装配并强制 `:ffi-js`/`:ffi-py`/`:ffi-c` 能力位检查。
   - 实现宿主薄原语 `ffi/get`、`ffi/set!`、`ffi/invoke`、`ffi/new` 与独立机制宏 `.` / `.!`（支持链式 `(. obj a b (c 1) d)`）、点前缀简写 `(.method obj a)`、点链符号 `a.b.c`（值位/头位保留 `this`），以及 `#'_/fn`、`#'obj.fn`（绑定 `this`）、`#'.trim`（未绑定选择器）的 `#'` 完整兼容。
3. **合同测试（先行）**：
   - `package_v2_lock_contract.rs`：传递依赖、依赖重命名、菱形多主版本共存、edition 混用、`--frozen`/`verify` 审计。
   - `ffi_module_v1_contract.rs` + `dot_interop_macro_contract.rs`：QuickJS / WASM 外语模块导入、能力位 fail-closed、continuation barrier、`.` 链式/`a.b.c`/`#'obj.fn`/`#'.trim` 兼容矩阵。
4. **退出条件**：包管理合同 + FFI 合同全绿；WASM 包重编验证通过（`tools/build-wasm.sh`）。

---

### Phase 5：谓词收敛、Shape 兼容层、对象修复与内核瘦身（预计 1 周）

**目标**：收敛 3 谓词 + `cl` Shape，修复 ZOS `Object` 与数值/标准库痛点，将核心特殊形式从 59 压至 18 并完成单点脱糖。

1. **相等谓词、对象身份与标准库修复**：
   - 核心保留 `eq?`（补齐 `Object`/`Continuation` 自反性）、`=`（与 `Hash` 100% 绑定、`(= 1 1.0) => false`、`(= 0.0 -0.0) => true`、满足传递性）、`==`（跨类型数值相等）。
   - 修复 `Value::Object` 克隆改为 O(1) `Gc` 句柄共享 + 单调唯一实例 ID；补 `(quot a b)`、`json-stringify` 有理数处理、`json-parse` `:key-fn`、Vector `assoc`、`includes?`、`pair?`、`map`/`filter`/`take`/`drop` 保型返回。
   - 清理 `libs/std/{persistent,protocol,entity}.zio` 中的冲突覆盖。
2. **Shape 兼容层**：
   - 新增 `zio/shape/cl`（吸纳 `libs/std/cl.zio` 及 `eq`/`eql`/`equal`/`equalp`/`lambda`/`dolist`/`prog1`/`ignore-errors`/`handler-case`），通过模块头 `(shape cl)` 注入；合同钉死 Shape 不得改变命名空间、真值、数值与读取器。
3. **核心特殊形式 59 → 18 与单点脱糖**：
   - 9 个伪特殊形式降为内置函数，16 个派生形式上移至 `core.zio` 宏，解构与多元数脱糖统一收敛至展开层单点完成；`evaluator.zio` 降级为独立参考库（从核心阻塞链解绑）。
   - 同步刷新 `docs/book/syntax-reference.org`、`language-reference.org` 与 `tests/conformance/` 一致性套件。
4. **合同测试（先行）**：
   - `equality_v1_contract.rs`、`object_identity_contract.rs`、`shape_isolation_contract.rs`、`core_special_forms_contract.rs`。
5. **退出条件**：全量门通过，核心特殊形式清单精确为 18 项，三面重复脱糖代码清零。

---

### Phase 6：生态应用重写与 v1.0 合拢验收（预计 1–2 周）

**目标**：解除 `apps/groiz` 与 `apps/loom` 锁死在 `v0.5.0` 的双层子模块嵌套，按 v1.0 冻结语义重写三大应用，实现 `zios` 全仓统一版本。

1. **依赖合拢**：`apps/groiz` 与 `apps/loom` 解除 `../../loom/zio` 旧指针，统一指向 monorepo 根 `zio/`。
2. **按 v1.0 语义重写**：`zio/apps/server`、`apps/groiz`、`apps/loom` 全面迁移至全 `/` 声明式模块、彻底 Lisp-2 `#'`、`try/catch` 宏与结构化条件（删除业务层手写 `*error*` 字符串剥壳与 `load` 拼接）。
3. **端到端验收**：三大应用完整启动与业务集成测试通过，完成 v1.0 发行准备。

`groiz` 与 `loom` 按仓库边界在各自仓库迁移。Phase 6 开始时应在上层工作区核对实际依赖指针，再落地第 1 项。

---

## 三、全量验收门（每个 Phase 合并前必跑）

遵循 `zio/AGENTS.md` 验收口径，迭代期跑定向合同，合并前跑全量门：

```bash
# 1. 定向合同（示例）
cargo test --locked -p zio-core --test <contract_name>

# 2. 全量 Rust 验收门
RUST_MIN_STACK=134217728 cargo test --locked --workspace --all-features --exclude zio-lang
cargo test --locked -p zio-lang

# 3. 仓库计数与生成物一致性
bash tools/project-status.sh --check

# 4. langs/ 有变更时重编 WASM
bash tools/build-wasm.sh
```

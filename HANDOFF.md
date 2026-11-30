# v0.8 地基战役 — 交接临时文档（2026-11-30）

> **临时文档**：本文件只服务于「换一个 agent 接着推」。交接完成后即可删除，不要把它当规范文档引用。
> 规范正本仍在 `docs/design/spec/`、`docs/design/adrs.org`、`docs/plan/v0.8-program.md`、`docs/plan/foundation-program.md`。

---

## 0. 一句话状态

语义内核（批次二）全部落地，Wave C 第一项（ADR-081）落地，**整包回归全绿**；全部成果**已提交并推送**到 `origin/wip/v0.8-program-checkpoint`（版本 0.7.4，wasm 产物已重建）。收尾时用 wasm 探针又挖出一个真实实现缺口：**ADR-080 docstring 只覆盖 AST 面**（见 §4.1）。下一项按序是 **ADR-080 三面补齐 → ADR-085（类型层级与槽协议五态）**。

---

## 1. 位置与工作树状态（**最重要，请先读**）

| 项 | 值 |
| --- | --- |
| 仓库路径 | `/Volumes/Data/Projects/zios/zio-v08`（本机）；**换机后从 `origin` 拉取即可** |
| 分支 | **成果已合并进 `main`**（fast-forward，无合并提交）；`wip/v0.8-program-checkpoint` 与 `main` 同点 |
| HEAD | `main` 上的最后一个提交＝wasm 产物重建；提交链：`40e2035` 代码与合同 → `b57e994` 文档同步 → `4681744` 版本 bump 0.7.3→0.7.4 → `4b4909a` ADR-080 三面缺口登记 → `96f9283` wasm 产物重建 → `943698c` 修 examples 集合用法 → `842d7ee`/`869521a`/`45d8be8`/`02b59e8` 交接与门径记录 → `docs` 全量门记录 → `chore(wasm)` main 版产物 |
| 改动规模 | 本轮共 **130 个文件**（108 改 + 22 新增），已落提交并推送 |
| 提交状态 | **已按用户授权提交并推送到 `origin/main`**（fast-forward，18 个提交）；同时推送到 `origin/wip/v0.8-program-checkpoint`；版本 0.7.4；wasm 产物已重建并带 stamp（ref=main） |
| 换机接续 | `git fetch origin && git checkout main && git pull` → 读本文件 → 按 §4 顺序继续（要另起分支就 `git checkout -b wip/<名字>`） |

**换机后注意**：本轮成果全部在提交里并已进 `main`，**不再有未提交工作树**。若你在换机后看到未提交改动，那是你自己新开的活，不是本轮的遗留。

**本轮提交与推送**（2026-11-30，用户明确授权「整合到最新的分支 / 提交推送」；此前项目纪律是 push/PR 归用户所有，下一轮是否继续自行提交按新指令为准）：

```
40e2035 feat(v0.8): 批次二语义内核十项 + Wave C 第一项 ADR-081 落地
b57e994 docs(v0.8): 规范/ADR/计划/书同步批次二与 ADR-081，补任务汇总与交接单
4681744 chore(release): 版本 0.7.3 → 0.7.4（合并 main 前的版本账目）
4b4909a docs(v0.8): 登记 ADR-080 docstring 的三面覆盖缺口（wasm 探针实测）
96f9283 chore(wasm): 重建站点引擎产物——批次二语义内核 + ADR-081 + 0.7.4
943698c fix(examples): basics 的集合成员判定改用 contains?（ADR-069 后 get 不再适用于 Set）
869521a docs(handoff): 更正 fmt 债数字
45d8be8 docs(handoff): 记 org/CJK 渲染测试的环境缺口
02b59e8 docs(plan): 验证基线补整工作区快门结果与 fmt 门账目
（其后）docs: 记全量门结果 ／ chore(wasm): main 版产物（ref=main）
```

**合并 main 的门径记录**：合并前跑了 AGENTS.md 的两条门命令——`cargo test --locked --workspace --all-features --exclude zio-lang` → **121 套件 / 1472 测试 / 0 失败**（含 self-hosting 四条），`cargo test --locked -p zio-lang` → **13 通过 / 0 失败**。首轮门红过（`zio-cli` 示例合同），修 `examples/basics.zio` 后重跑全绿。合并是 fast-forward，无合并提交。

本轮涉及的新增文件（**已在提交里**）：

```
langs/core/src/barrier.rs            langs/core/src/doc.rs          langs/core/src/hygiene.rs
langs/core/src/reader/doc.rs         langs/core/src/special/doc_forms.rs
langs/core/tests/amop_contract.rs                langs/core/tests/update_class_contract.rs
langs/core/tests/collections_set_contract.rs    langs/core/tests/continuation_barrier_contract.rs
langs/core/tests/docstring_contract.rs           langs/core/tests/future_contract.rs
langs/core/tests/lisp2_strict_head_contract.rs   langs/core/tests/syntax_object_hygiene_contract.rs
langs/core/tests/uninitialized_binding_contract.rs
langs/core/tests/wasm_barrier_contract.rs        contribs/native/js/tests/barrier_contract.rs
contribs/native/py/tests/barrier_contract.rs     langs/core/benches/capture_bench.rs
docs/plan/foundation-program.md                  docs/design/drafts/（ADR-077..086 五段全文）
benchmarks/history/capture-anchors-2026-11-2{9,30}.md
```

本轮顺手清掉的垃圾工件：`a/`（`patch` 失败留下的旧文件副本，内容是 15:57 的旧快照，已确认是真实文件的子集）与 `Oops.rej.orig`（rej 备份）。

---

## 2. 本轮完成的三件事

### 2.1 ADR-062 —— 前向引用／未初始化绑定的一等状态（收尾对账）

冻结的分界（写进 `docs/design/spec/04-evaluation.org` R-EVAL-10 与 `adrs.org` ADR-062 决定 2）：

- **顶层是渐进环境**：名字在其 `def` 执行前不在环境里 → 顶层前向引用 = `SymbolNotFound`。
- **词法作用域进入时预留定义** → 作用域内前向引用 = `UninitializedBinding`。
- 重定义的初始化式读到自己 = pending，不是旧值。

合同：`langs/core/tests/uninitialized_binding_contract.rs`（14 条，三面全跑）。

### 2.2 ADR-068 —— `update-class` 事务化提交 + 惰性实例迁移

- 类名指称**一个逻辑类**；`ClassIdentity` 持当前版本指针，提交 = 原子切换目标。
- `update-class name supers slots migrations` 是事务：diff 槽增/删/`:type` 类型变 → 缺迁移函数即**拒绝并回滚** → 通过才提交。
- 惰性迁移：实例首次被触达时升级；迁移失败**留旧版本并报错**（不破坏在途数据）。
- 在途版本钉：分派解析时钉帧，最外层钉胜出（同 ADR-081 的方法表快照同构）。
- 迁移函数形状 `(fn (old) new-value)`；`old` 是**关键字键的旧槽映射**；被删槽的迁移函数是**确认**（结果丢弃）。

落点：`langs/core/src/zos/class.rs`（事务核心）、`zos/object.rs`（`ClassIdentity`/`ClassVersion`/`InstanceView`）、`special/zos_forms.rs`、`interpreter.rs`、`vm/engine.rs`、`builtins/zos_access.rs`、`zos/apply.rs`、`value.rs`。
合同：`langs/core/tests/update_class_contract.rs`（10 条，三面全跑）。
旧 `zos_contract.rs` 三条重定义合同已按迁移协议改写。

### 2.3 ADR-081 —— AMOP 开放点边界（Wave C 第一项）

- 「可见即可扩展」：扩展是**追加**并清派发缓存；方法集**全局共享**；在途调用按进入时的方法表**快照**；歧义规则保留（注册顺序不决定结果）；内建 GF 扩展点默认关闭。
- 目标解析两形态类型化：
  - `GenericFunctionNotFound` → catch 类别 `symbol-not-found`
  - `NotAGenericFunction` → catch 类别 `type-error`，消息带 `defgeneric` 指引

落点：`langs/core/src/zos/gf.rs`（`resolve_method_target` 共享解析器）、`error.rs`（两个新变体 + 全部 span 补齐）、`special/zos_forms.rs`、`interpreter.rs`、`vm/engine.rs`、`builtins/query_metadata.rs`。
合同：`langs/core/tests/amop_contract.rs`（6 条，三面全跑）。

---

## 3. 验证基线（交接时可直接引用）

**已跑通并核对过**：

```
# 整包（跳过 self-hosting 四条）
RUST_MIN_STACK=134217728 cargo test -p zio-core --no-fail-fast --tests \
  -- --skip the_compiler_compiles_itself_to_a_fixed_point \
     --skip the_compiled_compiler_compiles_programs \
     --skip compiled_and_interpreted_agree_on_behavior \
     --skip malformed_portable_compiler_inputs_are_rejected
# 结果：70 套件 ok / 979 测试通过 / 0 失败（逐行核对过 test result 行，无一条非 ok）
```

- `docs/plan/status.md` 已用 `tools/project-status.sh` 重生成：Rust tests **1481** / 特殊形式 **59** / native 绑定 **192** / 示例 **14** / crates **10**。
- ADR-068 之后额外跑过 `--features wasm` 编译 + barrier 4/4；js/host/cli crate 编译通过。
- ADR-081 之后：`cargo check --workspace --all-targets` **通过（exit 0）**，只剩 3 条无害的 unused-import 警告（`contribs/native/host/tests/ffi_contract.rs:13`、`langs/core/tests/nonfinite_float_contract.rs:180`、以及 toolchain_contract 一条）——顺手清掉即可，不影响任何行为。

**合并 main 前的全量门（已跑，2026-11-30 18:03）**：

```
RUST_MIN_STACK=134217728 cargo test --locked --workspace --all-features --exclude zio-lang
# → 121 套件 ok / 1472 测试通过 / 0 失败
#   含 self-hosting 四条：编译器自举固定点 / 编译面编译程序 /
#   编译面与解释面行为一致 / 畸形可移植编译器输入被拒 —— 全部 ok
RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang
# → 13 通过 / 0 失败
```

- **首轮门红过**：`zio-cli` 的示例合同抓出 `examples/basics.zio` 仍用 `(get <set> k)`（ADR-069 之后 Set 无关联值，`get` 是类型化错误）→ 改 `contains?` → 重跑全绿。
- **fmt 门账目**：HEAD 上 **463 个预存在违规文件**（CI 有 `cargo fmt --all -- --check` 一关，本轮未动它们）；本批 **149 个触碰文件与违规清单交集为 0**，未新增违规。
- **未跑**：`cargo test --locked -p zio-lang` 之外无遗漏；`--features wasm` 的**真机 wasm 目标**测试未跑（wasm 产物用 Node 探针验过，见 §7）。

---

## 4. 下一批顺序（**按此推进，不要重开讨论**）

继承授权口径：「按推荐顺序开工、完成所有计划、定期检查进度、可以用子 agent」。

### 4.1 第 0 项（新发现，优先做）：ADR-080 三面补齐

**这是本轮用站点 wasm 产物探针挖出来的真实实现缺口**，已登记进规范（09 章 VERIFY-ZOS-2、00 章「实现覆盖面」）、adrs.org ADR-080 状态行、计划的任务汇总段。

**事实**：ADR-080 的注释归附与 `(documentation x)` / `(set-documentation x doc)` **只在 AST 面实现**。同一段源码

```
(def seed 0)
;; the doc of f
(def f 1)
(documentation 'f)
```

三面实测：**AST 面 → `"the doc of f"`**；**meta 面 → `symbol not found: documentation`**；**VM 面 → `symbol not found: documentation`**。

- 根因：AST 面靠 `langs/core/src/special/mod.rs` 的特殊形式处理 + `langs/core/src/reader/doc.rs` 的 reader 归附；meta 面（`interpreter.rs` / `assets/interpreter/evaluator.zio`）与 VM 面（`assets/compiler/compiler.zio` / `vm/engine.rs`）**零处**实现。
- 为什么既有合同没抓到：`langs/core/tests/docstring_contract.rs`（14 测）只调 `bootstrap::eval_source`（**单面**）。
- 影响面：站点 playground 的 wasm 走 VM 面 → `(documentation x)` 在站上直接不可用；任何以 doc 为输入的工具链在 meta/VM 面拿不到 doc。
- **规范不变**：语言合同本就是三面一致要求，这是实现缺口不是规范让步。

**落点预估**：meta 面 `assets/interpreter/evaluator.zio` + `src/interpreter.rs`；VM 面 `assets/compiler/compiler.zio`（发射 doc 载荷）+ `src/vm/engine.rs`（落到值上）+ `special/mod.rs` 同形访问器；`docstring_contract.rs` 改三面跑（**这一步就是防回归的关键**）。与 ADR-061 语法对象阶段耦合——非 def 形式的 doc 本就只住语法对象，先把 def 族在两面打通。

### 4.2 下一项：ADR-085 类型层级与槽协议五态

裁决已冻结（`docs/design/drafts/adr-085-type-hierarchy-slots.org` 第 53 行合同清单），落地要点：

1. **类型判定入口唯一**：`is-a` 按类身份 + C3 继承链判定，判定函数单一入口。
2. **槽五态读法**：不存在 / 未绑定 / nil / 只读 / 被拒（后两态 Tier1 以「载体未达」形态钉住，写入口落地时改断言）。
3. 槽未绑定读 → `UninitializedBinding` 同族形态（复用 ADR-062 形状，槽名 + 定义位）。
4. **initform 求值时机**：实例创建时求值；失败 → 构造失败，不留半初始化实例。
5. **initarg 覆盖次序**：优先于 initform；重复后者覆盖；指向不存在槽 → 类型化错误。
6. 分支返回不同类型合法不报错（正例）+ 按实际类分派。
7. 类重定义后按提交后版本判定（与 ADR-068 同批）。

落点：`zos/object.rs`（`SlotDefinition` 增未绑定表示）、`builtins/zos_access.rs`（`slot_value_fn` 增未绑定读法）、`special/zos_forms.rs`（`do_defclass` 解析并保存 initform——**定义时只解析不求值**；`make_instance` 求值 + initarg 覆盖次序）、`error.rs`。
规范：09 章 R-ZOS-01/R-ZOS-02/R-ZOS-05，11 章 R-ERR-05 不动。
**新合同**：新建 `langs/core/tests/type_hierarchy_contract.rs`（七条，三面全跑）。
⚠️ **可观察行为变化**：现状「未绑定读出 nil」变成「读出 `UninitializedBinding`」，属修正，但会改变既有类实例读法 —— 合并说明里必须点名。

### 4.3 之后

| 顺序 | ADR | 内容 | 合同清单锚点 |
| --- | --- | --- | --- |
| 3 | ADR-082 | CFFI Tier1（C ABI 面第一层合同：映射集 + 所有权 + 授权 + 回调入屏障清单） | `cffi_contract.rs` 八条；落地不得早于 065 屏障合同（已落地） |
| 4 | ADR-083 | module 合同冻结（两执行面等价 + 显式失败 + 导出面 + 授权面 + conformance 覆盖） | 见 `docs/design/drafts/adr-083-module-contract.org` |
| 5 | ADR-084 | unbound-capability 解耦（唯一授予机制 + 统一 fail-closed + 解耦 + 显式 unbound） | 见 `docs/design/drafts/adr-084-unbound-capability.org` |
| 6 | 诊断面 | ADR-062 的**警告级静态诊断**（诊断基础设施尚未建，依赖面先找齐） | `docs/design/spec/11-errors.org` |

每项落地后必须同步四份文件（**单写者归主 agent**：spec / plan / adrs.org / 书）：
`docs/design/spec/*.org`（章节合同）、`docs/design/adrs.org`（状态行）、`docs/plan/v0.8-program.md` + `docs/plan/foundation-program.md`（队列与波次）、`docs/book/language-reference.org` + `docs/book/syntax-reference.org`（面向用户的语法/语义面）。

---

## 5. 已登记挂账（不要当成新 bug，也不要悄悄修掉）

**跨面分歧（预存在，登记在 `docs/plan/v0.8-program.md` 第 110 行）**：

- ② **模块内头位调用** —— `(module :m … (defgeneric g (x)) (g 1))` 在 **AST/VM 面接受**，**meta 面拒绝**（模块 env 在 meta 面是 `:new` 帧）。根因：ADR-072 头位分层只有「词法帧 / 全局层」两档，模块 env 归哪一档三面不一致。非 ADR-081 引入。**影响面：模块内不得裸头位调用模块本地值槽里的泛型函数（用 `funcall`）** —— `amop_contract.rs` 已按此写合同。
- **局部 `defun`** —— `(let [] (defun f [] 42) (f))` 在 AST/meta 面接受（42），VM 面拒绝（`defun is top-level only`）。按 ADR-021「VM 是语义权威」与 ADR-083「两执行面必须等价」，这是 AST/meta 面偏宽的旧缺口。非 ADR-072 引入。**影响面：`defun` 不能当「局部函数绑定」的迁移替身**（局部帧内的函数绑定只能用值槽 + `funcall`，或 `flet`/`labels`/`letfn` 的函数槽）。

两项都排进「三面等价」专项，**不是本轮的事**。

其他挂账：

- **实现缺口 ③（docstring 只到 AST 面）**：见 §4.1，本轮新发现，已登记进规范与 ADR 状态行；补齐是下一批第 0 项。
- ADR-062 的**警告级静态诊断**（诊断基础设施未建）。
- 全量门（self-hosting 自举 ~72 分钟）只在合并阶段跑，迭代期一律 `--skip`。
- ADR-069 Set 全链已落地但合同在 `collections_set_contract.rs`；ADR-080 docstring 值字段落地排期读 ADR-077 定稿。

---

## 6. 操作纪律（沿用，别改）

1. **迭代期测试必须带** `RUST_MIN_STACK=134217728`，并 `--skip` self-hosting 的四条用例（否则误触发 72 分钟全量门）。
2. **全量门只在合并时跑**（用户 2026-11-22 定）。
3. **push / PR 归用户所有**：不擅自提交、不擅自推送、不擅自开 PR。
4. **后台 agent 必须独立 worktree**（共用 checkout 会出 HEAD 被切走 / 三方混树 / cargo 编到 WIP 的事故）。
5. **spec / plan / adrs.org 单写者归主 agent**：子 agent 改代码与合同文件，**不改**这三类文档。
6. 子 agent 报「exceed quota limit」是**配额不是代码错**：先 `SendMessage` 续跑（保住进度）→ 换 `minimax-flash-worker` / 切窄任务 → 提示词明写省 token。并发 ≈ 2。
7. **设计裁决口径**：用户 2026-11-28 立 ——「不用考虑成本，主要正确性和后续发展」。出方向建议时**不许**用「工程量大 / 另立战役」降级方向；成本只进排期。
8. 三个执行面（AST evaluator / meta interpreter / instruction VM）的**语言可观察行为必须一致**，新合同**三面都跑**。
9. **wasm 产物纪律**（AGENTS.md）：改 `langs/` 源码后必须 `tools/build-wasm.sh` 重建并与源码**一并提交**——`apps/site/public/wasm/zio_core.{js,wasm}` 是**入库产物**，不重建 = 站点 playground 静默跑旧引擎。仓库惯例是分两个提交：先提交源码/文档，再重建 wasm（stamp 指向源码提交）单独提交。

---

## 7. 本轮踩过的坑（省下一个 agent 的时间）

- **`patch` 失败会留垃圾**：`a/langs/core/src/...` 形式的目录树 + `*.rej.orig`。每次补丁前先看目标是否存在，失败后手工清干净（已清）。
- **`pgrep -f "cargo test ..."` 会匹配到等待脚本自己**（shell 命令行里含同样字符串）→ 等待循环**永不退出**。本轮残留 14 个僵尸等待任务，已全部停掉。**下次别用 `until ! pgrep -f ...` 的写法**，改成读日志文件或用任务 ID。
- **`grep | tail` 管道的 exit code 是管道末端（tail）的**，不代表 cargo 通过。**必须回读日志核对 `test result:` 行**（本轮已逐行核对）。
- **macOS 没有 `timeout` 命令**。
- **`im::Vector` 没有 `as_slice`**；`parent_handle()` 返回 `Option<&Gc<Env>>`（要 `.cloned()`）；`HashMap` 与 `im::HashMap` 混用会编译错。
- **三面「类判定」不能用 flags 精确值**（加 `CLASS_OBJECT` 标记后要改成 `contains()`，否则 `query_contract` 挂）。
- **多形式方法体**：`defmethod` body 多个表达式曾被当成调用 —— AST/meta 面改走 `compose_body` / `zi-e-body-node`。
- **模块语法是** `(module :name :export [a b] body…)`，**不是** `(:export …)`。
- **`Class` 字面量新增字段后**，所有构造点（`image/mod.rs`、`image/restore.rs`、`wasm.rs`、`providers.rs`、`experiments.rs`、各测试）都要补 `version: None`。
- **`SaveSpec` 缺 `strip_doc`**（ADR-080 遗留）会让 `zio-cli` 测试目标编译失败。
- **rustfmt 门在 HEAD 上已经是红的**：`cargo fmt --all -- --check` 在本批次**之前**就有 **463 个文件**不合规（HEAD 原样即不合规），而 CI（`.github/workflows/ci.yml`）有 `cargo fmt --all -- --check` 这一关。**本批次 149 个触碰文件与违规清单交集为 0**（本批新增/修改的文件全部 fmt 干净），**没有顺手格式化那批预存在文件**（避免冲掉无关改动）。下一个 agent 若要修 fmt 债，建议单独一个提交——那是 463 个文件的活，量很大，别混进语义批次。
- **rustfmt 必须带对 edition**：workspace 是 `edition = "2024"`，`rustfmt --edition 2021` 会在含 let-chains 的文件上直接报错（`let chains are only allowed in Rust 2024 or later`）。
- **重建 wasm 产物后必须跑探针**——本轮就是靠它挖出 ADR-080 的三面缺口（见 §4.1）。探针写法（Node 加载 web 目标产物）：
  ```js
  import { readFileSync } from 'node:fs';
  const dir = './apps/site/public/wasm';
  const mod = await import(`${dir}/zio_core.js`);
  mod.initSync({ module: readFileSync(`${dir}/zio_core.wasm`) });  // web 目标：传字节走 initSync
  console.log(mod.build_info());
  const s = new mod.ZioSession();
  console.log(s.eval('(* 6 7)'));      // 42
  ```
  `build_info()` 能直接看到 version / commit / ref / build_time —— **产物是否带对 stamp、页面页脚戳是否与 main sha 一致，就看这一行**。注意 wasm 走 **VM 面**：AST 面能跑的东西在 wasm 里可能没有（`(documentation x)` 就是这么没的）。
- **多面合同要显式三面跑**：`docstring_contract.rs` 只调 `bootstrap::eval_source`（AST 面），14 条全绿却漏掉 meta/VM 两面的整块缺失。**新合同一律三面**（AST/meta/VM），单面合同当半个合同看。
- **迭代期回归必须跑整 workspace，不能只跑 `zio-core`**：本轮迭代期门只跑了 `cargo test -p zio-core`（70 套件 / 979 测试全绿），**漏了 `zio-cli` 的示例合同**——全量门第一站就红：`examples/basics.zio` 用了 `(get #{:red} :red)`，而 ADR-069 把 Set 定成独立值类型后 `get` 对集合是类型化错误（改为 `contains?` 已修）。**语义变更（ADR-069/072/086 等）会打到 `langs/cli`、`contribs/*`、`tools/zio`、`examples/` 这些不在 core 里的面**，改完语义必须跑整 workspace。门命令见 `docs/plan/release.md`：`cargo test --locked --workspace --all-features --exclude zio-lang`。
- **全量门用 `--no-fail-fast` 跑一遍**再收口：cargo 默认在第一个失败目标就停（`error: test failed, to rerun pass ...`），后面的失败看不到。先用 `--no-fail-fast -- --skip <self-hosting 四条>` 快速找全失败，改完再跑带 self-hosting 的权威门。
- **org/CJK 渲染测试跑不了（环境缺口）**：`node tools/test-org-cjk.mjs` 需要 `apps/site/node_modules` 里的 `unified` 等依赖，本机没装（`ERR_MODULE_NOT_FOUND`）。它**不在全量门里**（CI 没有这个 job，release.yml 只涉及 npm registry），但改完 `.org` 文档若想验渲染，得先在 `apps/site` 装依赖。本轮改过 spec 00/09 章、adrs.org、v0.8-program.md、foundation-program.md，org 结构未做渲染验证——下一个 agent 若要跑站点，先补依赖。

---

## 8. 关键文件索引

| 用途 | 路径 |
| --- | --- |
| ADR 正本（86 条） | `docs/design/adrs.org` |
| ADR 五段全文草稿 | `docs/design/drafts/adr-077..086*.org` |
| 规范正文 | `docs/design/spec/00-conventions.org` … `14-profiles.org`（09 = 对象/ZOS，11 = 错误，04 = 求值） |
| 战役计划与队列 | `docs/plan/v0.8-program.md`、`docs/plan/foundation-program.md`、`docs/plan/feature-matrix.md` |
| 状态页（脚本生成） | `docs/plan/status.md`（`tools/project-status.sh` 重生成；`--check` 校验） |
| 面向用户的书 | `docs/book/language-reference.org`、`docs/book/syntax-reference.org` |
| 类/事务核心 | `langs/core/src/zos/class.rs`、`langs/core/src/zos/object.rs` |
| 泛型函数 / 扩展点 | `langs/core/src/zos/gf.rs`、`langs/core/src/zos/apply.rs` |
| ZOS 特殊形式 | `langs/core/src/special/zos_forms.rs` |
| 三面接入 | `langs/core/src/interpreter.rs`、`langs/core/src/vm/engine.rs`、`langs/core/assets/compiler/compiler.zio`、`langs/core/assets/interpreter/evaluator.zio` |
| 本轮新增合同 | `langs/core/tests/uninitialized_binding_contract.rs`、`update_class_contract.rs`、`amop_contract.rs` |
| 下一项合同（新建设） | `langs/core/tests/type_hierarchy_contract.rs`（七条） |

---

## 9. 交接自检清单

接手 agent 开工前逐条确认：

- [ ] 在 `/Volumes/Data/Projects/zios/zio-v08`，分支 `wip/v0.8-program-checkpoint`；换机则先 `git fetch origin && git pull`。`git status` **应当是干净的**（本轮成果已全部提交）；若多了 `a/` 或 `*.rej.orig` 说明有人新打了补丁没清。
- [ ] 读过 `docs/design/drafts/adr-085-type-hierarchy-slots.org` 全文（合同清单在第 53 行）。
- [ ] 跑过一遍定向基线确认环境可用：
      `RUST_MIN_STACK=134217728 cargo test -p zio-core --test amop_contract --test update_class_contract --test uninitialized_binding_contract --test zos_contract --test query_contract`
- [ ] 知道 spec/plan/adrs.org 单写者归主 agent；知道**提交与推送已获用户本轮授权**（下一轮是否继续自行提交，按新指令为准）。
- [ ] 知道迭代期测试要带 `RUST_MIN_STACK` 并 `--skip` self-hosting 四条；**全量门只在合并 main 前跑一次**。
- [ ] 知道下一项是 ADR-085，且知道它带一个**可观察行为变化**（未绑定槽读出 `UninitializedBinding` 而非 `nil`）。
- [ ] 知道 §7 的 rustfmt 债：HEAD 上本来就有 74 个文件不合规，本批次只格式化了本轮触碰的 11 个；修 fmt 债请单独一个提交。

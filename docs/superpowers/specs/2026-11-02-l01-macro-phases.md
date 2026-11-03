# L01 规格：宏阶段、hygiene 子集与展开能力（EKO-003 输入）

日期：2026-11-02。状态：**Proposal / L01 工作包规格草案，未采纳**。现状为语料与既有合同核证；syntax object／跨模块宏等目标只登记方向，不在本文冻结任何 API。

关联：[架构评审](../../language-ecosystem-review.md) §4.2 · [路线图](../../ecosystem-roadmap.md) L01 行、EKO-003 · [语言参考](../../language-reference.md) 宏与 eval 小节 · L00–L02 既有合同。

语料（本 checkout 实跑，2026-11-02，macOS arm64，HEAD 5795dce fresh build）：

- `examples/corpus/macro-phases.zio`（AST 面与 native VM 面输出逐字节一致）

## 1. 现状合同（已实现，语料核证）

| 观察 | 语料输出 | 依据 |
| --- | --- | --- |
| 过程宏接收未求值形式，展开一次 | `twice: 6`；`expand-1: (+ 3 3)` | special/macro 路径 |
| `macroexpand` 只重复展开最外层，不递归子式 | `expand outer only: (list (twice 3))` | builtins/macroexpand.rs |
| `eval`／`macroexpand*` 在全局环境查找，不捕获调用点词法绑定 | `eval global: 41`（局部 999 被忽略） | reference 明示 |
| syntax-rules 子集：顺序子句、`_` 通配、尾部 ellipsis、模板改名 | `syntax-rules clause: 1`；`ellipsis: (1 2 3)` | reference syntax-rules 小节 |
| 自由引用保持名字、调用点解析（非 definition-site） | reference 明示为已知边界 | — |
| 嵌套反引号按深度保护；`~@` 对 list/vector 都拼接 | `depth1: (a 2)`；`depth2: (a (quasiquote (b (unquote 2))))`；`splice vector: (0 10 20)` | special/data |
| 模板外 unquote 拒绝 | `bare unquote refused: :refused` | reader/evaluator 拒绝路径 |

**阶段差异（合法，不属分歧）**：AST 面在求值到宏调用时展开；显式 `compile_source` 在编译阶段展开。展开期 I/O 与运行期 I/O 不承诺跨阶段时序（reference 明示，L00 `macro_effects_obey_entry_phase` 合同固定）。本语料不包含展开期副作用，因此两面输出一致。

**编译期限制（现状合同）**：显式编译拒绝依赖运行时局部捕获的宏声明，报错而非取 nil（reference 明示）。

## 2. 本次建议（待采纳，均非现行 API）

对照评审 §4.2 与路线图 EKO-003（D05/D06）。目标按依赖排序；每项须独立规格与语料，本文只固定问题边界与验收要求。

### 2.1 跨模块宏的最小闭环（第一优先）

- 问题边界：宏在定义模块内可用；跨模块 `require` 后宏能否展开、展开时可见的绑定集合、缓存失效时机——现状无跨模块宏语料，本文不冒充已有行为。
- 建议验收（采纳后由实现包交付）：
  1. 定义模块导出宏，消费模块调用；AST 与编译面分别实跑同一语料。
  2. 宏引用的 helper 与宏同模块；helper 未导出时宏仍可展开（展开在定义环境），该行为须显式写进 reference。
  3. 修改宏定义后重新 require，消费侧看到新展开；旧制品（`.zioc`）的宏错误保留定义来源（已有合同，扩展到跨模块语料）。

### 2.2 syntax object 与卫生身份（远期，不设时间表）

- 方向登记（评审 §4.2 原文）：有词法绑定身份与来源链的 syntax object、definition-site/use-site 区分、展开阶段导入、编译缓存输入、宏执行能力。
- 验收要求：任何实现前先交付"同名遮蔽、调用/定义来源、缓存失效"三组语料（路线图 EKO-003 原文）；编辑器打开文件不得执行宏。
- 本文明确不采纳：`inline`／`#tag[=[...]=]` 外语块属 E00（未实现），不与宏阶段混排。

### 2.3 README 与哲学文档措辞（文档任务，无语义）

README"没有特殊形式不可用宏替代"强于哲学文档"宏依赖最小求值、绑定和控制原语"的论述。建议统一为哲学文档措辞——该任务随本文采纳一起做文档修订，不涉及执行面。

## 3. 验收与遗留

- 语料命令（实跑通过，exit 0，两面一致）：`cargo run -p zio-cli -- examples/corpus/macro-phases.zio`。
- 遗留：跨模块宏无现状语料（缺口已声明）；syntax-rules 的字面匹配非完整作用域等价（reference 已记）；编译期 helper 必须已在编译环境可用的限制维持现状。

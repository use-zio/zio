# L01 规格：名称、绑定与模块边界（EKO-002 输入）

日期：2026-11-02。状态：**Proposal / L01 工作包规格草案，未采纳**。现状部分为语料核证的事实；建议部分须逐项采纳后才能改执行面与 LSP，breaking 项只能在新版本边界生效。

关联：[架构评审](../../language-ecosystem-review.md) §B1/B2 · [路线图](../../ecosystem-roadmap.md) L01 行、EKO-002 · [语言参考](../../language-reference.md)。

语料（本 checkout 实跑，2026-11-02，macOS arm64，HEAD 5795dce fresh build）：

- `examples/corpus/binding-names.zio`
- `examples/corpus/modules-alias.zio`（运行：`cargo run -p zio-cli -- --lib-dir examples/corpus examples/corpus/modules-alias.zio`）

两文件在 AST 面与 native VM 面输出**逐字节一致**（对照命令见 EKO-004 规格 §3）。

## 1. 现状合同（已实现，语料核证）

### 1.1 顺序绑定与遮蔽

| 观察 | 语料输出 | 源码依据 |
| --- | --- | --- |
| `let` 与 `let*` 都按顺序绑定 | `let seq: 10`；`let* seq: 10` | special/data 与 special 绑定路径同用顺序初始化 |
| 后面的绑定对前面不可见 | `let forward-miss: :symbol-not-found` | 顺序求值 |
| 局部遮蔽不改外层 | `outer kept: 10` | 词法作用域 |
| 前向局部定义共享绑定：预留名在有外层绑定时读外层值，无外层时保持未绑定 | reference 合同（`forward_bindings_remain_unbound_until_definition`） | toolchain_contract.rs |

### 1.2 `set!` 的静默创建

源码：`langs/core/src/special/data.rs:141-163` `do_set`——`env.set_global` 失败（整条环境链无此名）时回退 `env.set`，在当前作用域**创建**绑定。

- 语料：`set! created global: 7`（未定义名经 `set!` 后可读，值 7）。
- 后果：拼写错误变成新状态，静态工具无法区分"更新"与"创建"——评审 §4.1 已列为建议修改项。

### 1.3 `and`／`or` 双重身份

- 特殊形式短路并保留原假值：`and short: false`；`or short: :ready`；`and nil kept: nil`；`and last: 3`。
- 标准库同名**函数**（`langs/core/assets/std/core.zio:87-102`）不短路——`fn and all eval: :error`（error 参数被求值）；并把假值归一为 `false`：`fn and normalizes: false`。
- head 为 `and`/`or` 走特殊形式；经 `apply` 或改名调用走函数。两套语义并存且行为差异真实可观察。

### 1.4 模块：导出、require、alias

| 观察 | 语料输出 |
| --- | --- |
| 不写 `:refer` 时**默认导入全部 exports，即使写了 `:as`** | `default-all double: 8`；`unreferenced triple still imported: 12` |
| `:refer` 只导入列出的导出 | `refer double: 10`；`refer hides triple: :symbol-not-found` |
| `:as` 是**关键字到值的映射**，不是命名空间 | `alias map get: 12`；`alias is a map: true` |
| `module.name/name` 限定访问走已加载模块公开绑定 | `qualified: 14` |
| 未导出的绑定保持模块私有；对私有名 `:refer` 拒绝 | `secret hidden: :refused` |

## 2. 本次建议（待采纳，均非现行 API）

对照评审 §4.1 与路线图 EKO-002（D02/D04）。每项给出：建议语义、breaking 边界、迁移语料要求。**以下均未采纳**；采纳前不改 AST／元循环／VM／LSP。

### 2.1 `set!` 拒绝未声明赋值 **[breaking]**

- 建议语义：`set!` 找不到既有绑定时报 `symbol-not-found`（或专用 `unbound-assignment` 类别），创建绑定的职责归 `def`。
- 版本边界：进入下一个语言版本；当前版本保持创建行为并在 reference 标注" transitional"。
- 迁移语料：`binding-names.zio` 的 `set! created global` 行为须先固化为"旧行为语料"（复制为 `examples/corpus/legacy/…`），新版本语料改为期望错误；提供 `(def x nil)` 前置声明作为迁移写法示例。
- 影响面：AST／元循环／VM 三面同步 + LSP 诊断 + std/libs 全量审计（现有代码是否依赖静默创建）。审计命令（引用枚举，图缺失降级为源码检索）：`grep -rn "set!" langs libs contribs examples apps --include=*.zio`。

### 2.2 `require` 默认导入收紧为显式 `:refer` **[breaking]**

- 建议语义：新版本中不写 `:refer` 只建立 alias/qualified 访问，不导入任何名字进当前作用域；`:refer [...]` 保持。
- 理由：默认全量导入造成名称碰撞与误读（语料 §1.4 第一行），alias-as-map 已经提供命名空间式的显式访问路径。
- 版本边界：与 2.1 同一版本；期间 reference 保持现状描述 + 迁移指引。
- 迁移语料：为现有每个 `require :as` 调用点补 `:refer` 清单或改为 alias 访问；审计命令：`grep -rn ":as" langs libs examples --include=*.zio`（现状约数须在采纳时重新枚举）。
- 真正的 namespace alias（`alias/name` 读取器语法）继续单独立项，不与本项捆绑。

### 2.3 `and`／`or` 规范为语法操作，同名函数改名 **[breaking]**

- 建议语义：`and`/`or` 仅作为特殊形式；标准库函数更名为 `all-truthy`/`any-truthy`（或直接删除，待采纳时定），消除"同名不同义"。
- 过渡：一版保留函数名并打印一次性废弃提示，下一版移除；提示不得改变求值结果。
- 迁移语料：`binding-names.zio` §1.3 已同时记录两套行为，是现成的对照语料。

### 2.4 `let`／`let*`（建议冻结现状）

- 两者同序是事实；建议 reference 已有的表述（"两者不是 parallel/sequential 对立"）保持，`let*` 明确为兼容别名，不新增语义。无 breaking。

## 3. 验收与遗留

- 语料命令（实跑通过）：见文首；AST/VM 面一致。
- 遗留：loop initializer 在外层求值已由 reference 记录（`loop_recur_and_tail_calls` 合同），本规格不再重复决定；`defpackage` 与 module 的关系维持 reference 现状（记录型），不冒充加载机制。

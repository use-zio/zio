# zio 包分层 SICP 结构审核 + loom 分离重构 — 2026-11-09

审核对象：dev @ 233ea06（PR #18 合并后）。方法：**SICP 分层判据**——与 [同日 SICP 完备性审核](2026-11-09-sicp-completeness-audit.md)（表达式级：语言能否表达 SICP 五章）互补，本轮是**结构级**：哪些代码属于"语言"，哪些属于"用语言写出的程序"。结论先行：**libs/loom、libs/learning 是领域程序不是语言库，应分离为独立 loom 项目；zio 内置包收敛为 std/numa/rill**；learn（learning）按用户指示先移除。

## 0. 执行摘要

1. **SICP 判据**：语言 = 原始元素 + 组合手段 + 抽象手段（1.1），实现为通用机 eval/apply（4.1，S6 已实证闭合）；SICP 自己的标准库（表、流、约束系统）全部**领域中立**，而 amb 求值器、逻辑系统是"建在语言之上的语言"（4.3/4.4 元语言抽象）——教材把它们写成独立的解释器程序，不是往核心里加原语。对照：zio 的 agent 编排（loom）、符号回归（learning）是amb 型领域层，与 groiz 同级，与 std/numa/rill 不同级。
2. **依赖方向实证（本次 grep 全量）**：`(require`/`(load` 全边清单显示 **loom/learning/interop 与 std/numa/rill 之间零交叉依赖**；唯一跨包边在应用层（apps/loom → libs.rill.cli，groiz → libs.rill + libs.loom）。numa/loom/learning 各自只有包内边。**分离不撕断任何包间引用**。
3. **一个机制缺口**：`--app-share` 是单值 `Option<PathBuf>`（langs/cli/src/main.rs），分离后 loom 应用需要同时授予 loom 包根与 zio 内置包根。本次改为可重复 `--app-share`（roots/读授权遍历全部；config 面新增 `:app-shares` 向量，`:app-share` 保留为首根的字符串以兼容既有消费者）。
4. **learn 移除无连带**：libs/learning 仅被合同测试与 examples/learn-demo.zio 引用，无其他包依赖。

## 1. SICP 分层判据

| SICP 概念 | zio 对应 | 判定 |
| --- | --- | --- |
| 通用机（4.1 元循环求值器） | reader/compiler/VM + assets 引导（interpreter/compiler.zio） | 语言本体，不动 |
| 原始元素 | natives（132 个）+ 核心数据塔 | 语言本体，不动 |
| 组合/抽象手段 | 宏、ZOS、package（WP-07） | 语言本体，不动 |
| 领域中立标准库（表/流/约束系统） | **libs/std、libs/numa、libs/rill** | **内置包**（随语言发布） |
| 建在语言之上的领域程序（4.3 amb、4.4 逻辑系统） | **libs/loom（agent 编排）、libs/learning（符号回归）、apps/loom、groiz** | **独立项目**；learn 先移除 |
| 语言边界（2.3.4/3.3 与外部世界的接口） | libs/interop（JS FFI 包装）+ contribs/native/* | 留 zio，随工具链发布，不计入内置包 |

判据的操作化问题：**这个包的词汇表是否为多个不相干领域服务？** persistent/datalog/protocol/entity/pipeline（std）、numeric/vector/tensor（numa）、cli 解析（rill）——是。agent 会话/候选协议/ACP/ui（loom）、符号回归配方（learning）——否，只服务 agent 生态。SICP 的分法相同：`put/get` 数据导向表进正文，amb 求值器自成一章。

## 2. 依赖方向实证

全量 `(require`/`(load` 边（grep @ 233ea06，libs + apps + groiz）：

```
rill/cli.zio          → （无）
std/*.zio             → （无，5 模块互不依赖）
numa/numeric.zio      → (load libs/numa/vector.zio)   包内
loom/external.zio     → :libs.loom.session             包内
learning/runner.zio   → (load runtime / learn/recipes) 包内
apps/loom/main.zio    → :libs.rill.cli + :libs.loom.{session,candidate,ui}   应用→包
apps/loom/{chat,oneshot,agents}.zio → :libs.loom.*                            应用→包
groiz/agent.zio       → :libs.loom.{agent,candidate}   应用→包
groiz/main.zio        → :libs.rill.cli                 应用→包
```

- **包间交叉边 = 0**。Rust 侧同证：langs/core/src 无任何 libs/ 引用；contribs/native/loom 测试仅引用 libs/loom/proposer.zio（随迁）。
- 依赖方向严格单向：core → assets → libs → apps。分离是把"应用→包"的边按宿主重接，不动包内边。

## 3. 分离设计

### 3.1 loom 仓库（zios/apps/loom，groiz 模式）

```
loom/
  libs/loom/{agent,session,acp,ui,candidate,proposer,external}.zio  # require 名不变
  apps/loom/{main,chat,oneshot,agents,serve}.zio + web/ tui/ emacs/ tools/ docker/
  apps/loom/loom            # launcher：--app-share $ROOT --app-share $ROOT/zio
  apps/loom/Dockerfile      # 构建 = zio 子模块 + loom 树（groiz Dockerfile 同型）
  contribs/native/loom/     # Rust 传输适配器 + 6 合同测试，自成 workspace
  Cargo.toml                # workspace（exclude zio，groiz 先例）
  .gitmodules               # zio → use-zio/zio，钉 tag
  README.md
```

- **require 零改动**：`:libs.loom.agent` = granted root 下 `libs/loom/agent.zio`，loom 仓库根即 granted root。
- **rill 来源**：应用经第二个 `--app-share`（zio 子模块）解析 `:libs.rill.cli`。包本身不依赖 rill，只有应用依赖。
- contribs/native/loom 随迁：它是 loom 应用的宿主适配层（其 Cargo.toml 自述 "not the Zio Loom library"——语言库不属于它，正好反过来成立：它属于 loom）。groiz 先例 = native crates 跟应用走。

### 3.2 zio 侧收敛

- 删除：`libs/loom/`、`libs/learning/`（learn 移除）、`apps/loom/`、`contribs/native/loom/`（workspace member 摘除）。
- 保留：`libs/{std,numa,rill,interop}`；lib_contract 摘除 agent/ui/candidate/external/proposer/learn/memory 七合同；let_lint 摘除两路径；learn-demo 示例与 manifest 行摘除。
- install.sh：`cp -R libs` 机械上无需改（目录已收敛），注释示例从 `:libs.loom.agent` 换为 `:libs.rill.cli`。
- 文档：architecture（包分层新章）、roadmap:58（Loom 复用已有库入口 → 独立项目）、work-packages（WP-11/WP-13 目标文件）、feature-matrix、release。

### 3.3 消费者适配

| 消费者 | 适配 |
| --- | --- |
| loom 应用 launcher | 双 `--app-share`（loom 根 + zio 子模块根） |
| groiz | .gitmodules 加 loom 子模块；launcher 双 share；candidate 管道 `:app-share` → `:app-shares` |
| zios monorepo | .gitmodules + README.org（结构本就预写为 zio/loom/groiz） |
| dokploy | loom-web 源改 lszio/loom（部署操作归用户，文档先行） |

## 4. 不做的事

- 不改任何 require 名（`libs/loom.*` 布局原样保留——包系统正式化是 WP-08 的事，届时再统一命名）。
- 不动 SICP 完备性审核已钉住的语义面；本轮纯结构迁移，无执行语义变更。
- learn 只删不迁（用户指示"先移除"；配方在 git 历史 + groiz native/learning 另有实现）。
- 不推送任何远端；新仓库只做本地 init，远端创建/推送等用户指示。

# 文档职责重整与集成验收

用户要求：先定义语言是什么，不把实现进度写进语言定义；`docs/` 放设计、架构、决策，`blog/` 放关键设计阐述，`book/` 放语法详解，独立 `plan/` 承载实现进度和后续工作依据。README 与 AGENTS 同步。此工作不改变运行时语义，不提交或发布。

## 职责与产物

| 位置 | 本轮处理 |
| --- | --- |
| `docs/README.md` | 设计索引与规范边界 |
| `docs/language-map.md` | 纯语言目标、能力关系与学习地图，不列当前实现矩阵 |
| `docs/zio-architecture.md`、`eval-pipeline.md`、`zos-spec.md` | 目标架构、阶段与控制、对象及MOP合同 |
| `docs/ai-language-interaction.md`、`libdoc-convention.md`、`glossary.md` | 探索、元数据与统一术语 |
| `docs/adrs.md` | 重写决定与替代关系；编号来源见[ADR迁移](adr-migration.md) |
| `book/` | 语法速查、详细参考与学习入口；八个独立示例保留 |
| `blog/` | 现有设计文章及迁入的哲学、持续演化、群体协作阐述 |
| `plan/` | 实现基线、路线图、工作包、基准、矩阵、统计、发行与部署 |
| `plan/history/` | 重写前设计、旧规格与计划、旧解释器教程等原文 |

## 迁移规则

- 原 `plan/feature-matrix.md`、`status.md`、`release.md`、`deployment.md` 移入 `plan/`。
- 旧 roadmap、ecosystem-roadmap、zio-task-list、language-ecosystem-review、language-design-decisions、project-direction、synthesis-plan 进入 `plan/history/`，不继续当当前入口。
- `docs/superpowers/specs/` 与 `plans/` 进入 `plan/history/specs/`、`plans/`。这些旧规格混合当时事实与目标，不据其状态重开已验收工作。
- 重写前的设计正文进入 `plan/history/design/`；旧图JSON也保留于此，不维护竞争决策图。
- 原语法参考移至 `book/`，原全文另存历史设计；源码/测试与历史运行说明归历史参考记录。
- 原book的十五章解释器实现教程及原README进入 `plan/history/book/`；不删除教学材料，也不继续把Rust实现教程当语法手册。
- 哲学、持续演化、群体协作文章移至blog，声明叙事语境，不充当core规范。
- 全部调用与链接切到新路径，不建立旧路径页、别名或symlink。历史正文保留，链接允许随布局重新定位。

## 集成文件

- 根与语言仓库 `AGENTS.md`、语言 `README.md`：文档职责及后续工作入口。
- Astro 内容集合、分节路由、导航树和链接变换增加 `plan`；设计/手册/阐述/计划分别可达。
- 贡献、语法与首页入口同步职责，不再引导至旧教程或混合状态的设计文档。
- 状态生成器使用 `plan/feature-matrix.md` 与 `plan/status.md`；安装装配携带 docs/book/blog/plan；Docker构建包含plan。

## 验收要求

1. 逐条确认迁移清单，原文历史可追溯，旧源文件无兼容占位。
2. 校验Markdown文件链接、锚点和站内路由；不能只校验站点build退出码。
3. 审阅docs，不能含源码行号、测试数、实施进度与发行状态；决策的采纳/提案/替代不是工程状态。
4. `cargo build -p zio-cli` 后，在fresh CLI逐块执行book八个zio示例并逐字比较stdout。
5. 运行状态生成器并刷新 `plan/status.md`，再运行 `bash tools/project-status.sh --check`。
6. `cd apps/site && bun --bun run build`；实际浏览器检查四栏目、ADR、语法例子和plan工作包的链接与渲染，检查窄屏导航。若使用Node运行Astro，需满足其版本要求，不能压掉版本错误。
7. 不将文档、构建和示例smoke扩大为完整Rust回归、WASM源码重建、全平台或性能验收。

## 后续工作入口

集成验收完成后，从[工作包](work-packages-wp-series.md)选择WP-01数值边界、WP-02编译器隔离或WP-03可信测量。它们不等待GC。若具体数值语义仍未裁决，先完成其设计部分，或选择可独立推进的其他包；不得因架构文档重写而直接开始全运行时重构。

## 本轮集成记录

记录日期：2026-11-04。本机 Linux x86_64；Rust dev/debug 与 Bun 1.4.3。工作区包含文档、注释引用、站点和装配变更；没有修改语言运行时行为、提交或发布。以下是实际运行，不替代其他工作包的验收。

| 检查 | 命令／场景 | 结果及范围 |
| --- | --- | --- |
| 文档迁移 | 清单中的49个原文件路径与历史目标核对 | 原路径均已移出，无兼容页；重写前设计另有完整存档，旧教程十五章及目录保留 |
| 文档引用 | 遍历仓库Markdown／MDX的本地文件及锚点 | 重整后的本地引用通过；历史外部checkout改为来源文字，未入库HTML/receipt明确说明，不伪造文件 |
| 设计职责 | 扫描docs源码路径、测试数、日期化验收与实施标签 | 设计正文无实施台账；README仅说明禁止混写的规则 |
| Rust CLI | `cargo build -p zio-cli` | 成功；保留CLI两项既有unused警告，不声称lint全绿 |
| 语法与README | fresh `target/debug/zio-cli -`，八组book程序及README程序 | 八例退出0、stdout逐字一致、stderr空；README输出Hello, Zio!与49 |
| 状态生成器 | `bash tools/project-status.sh`，刷新plan/status后 `--check` | `status check ok`；476是测试发现数，不是476项执行通过 |
| 站点 | `cd apps/site && bun --bun run build` | 成功生成静态站点及132页搜索索引；有chunk体积和中文stemming提示，不作无警告声明 |
| Chromium桌面 | 四栏目、ADR编号锚点、语法手册与工作包 | 标题／导航归属正确，语言地图Mermaid实际渲染，无图表错误 |
| Chromium窄屏 | 390px语法页与工作包、语言地图 | 修复长文件名、代码块及上下篇导航溢出；语法页八个代码块和八个探索入口可见；页面无横向溢出 |
| 独立装配 | `env ZIO_PROFILE=debug bash tools/install.sh /tmp/zio-docs-cutover-install-9537` | 成功；manifest包含docs/book/blog/plan代表文件；从/tmp以干净PATH/HOME调用安装后CLI输出42，不依赖checkout工作目录 |

### 环境与未扩大声明的范围

- 本机 `bun run build` 最初由Node 22.22.3执行，被Astro的 `>=22.23.4` 要求拒绝；改用显式Bun运行成功，没有降级依赖或关闭检查。站点贡献说明已记录两种运行前置。
- 共享浏览器daemon不可用，改用本次独立启动的headless Chromium/CDP完成实际页面检查；不是仅比对HTML。
- 站内巡检另发现库API生成页的53个符号目录锚点不匹配（例如 `zero?` 等含标点名称）。这些不是本次迁移的docs/book/blog/plan路径，生成器及其页面模板没有被本次改写；作为既有库参考缺陷记录，不能声称全站所有锚点均已修复。后续修复应统一目录href与实际生成heading的slug，验证含`?`、`=`、`->`和重复名称。
- 未执行完整Rust回归、WASM源码重建、Windows/macOS/MCU运行、跨语言测速、registry发布或线上部署；Docker上下文路径已同步，但未构建镜像。独立装配是本机debug smoke，不是release全平台验收。

WP-00的文档职责切换具备阅读、链接、构建、浏览器和独立装配证据；具体数值、MOP、FFI等语义细则仍按ADR的提案／采纳边界推进，不把这份集成报告当成语言设计全部冻结。

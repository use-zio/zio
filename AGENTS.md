# Zio 仓库工作约定

## 先读什么

1. `docs/design/index.org`、`docs/design/language-map.org`：语言定义与设计边界。
2. `docs/design/adrs.org`：已采纳、提议及被替代的决定；决策状态不是实现状态。
3. `docs/plan/README.md`、`docs/plan/roadmap.md`、`docs/plan/current.md`：路线图、当前里程碑、前置与验收。
4. 修改语法时同时读 `docs/book/syntax-reference.org` 与 `docs/book/language-reference.org`。

## 文档职责（必须遵守）

文档语料全部位于 `docs/` 下，按栏目分子目录：`design/` 与 `book/` 为 org，`plan/` 为 Markdown。站点只渲染产品面（`apps/site/content/` 的入门/语法/参考页 + 从源码提取的 API 页）；`docs/` 语料是仓库内部内容，不再作为站点路由发布。`design/`、`book/` 各文件以 `#+TITLE`／`#+DESCRIPTION`／`#+ORDER` 头部声明元数据，入口为 `index.org`；`plan/` 入口为 `README.md`。

| 目录 | 内容 | 不放什么 |
| --- | --- | --- |
| `docs/design/` | 语言设计、架构、协议、术语、ADR 与设计动机 | 完成率、已实现/未实施清单、测试数量、发布与实跑记录、实施计划 |
| `docs/book/` | 语法详解、用法、学习路径与示例 | Rust 实现教程、内部项目进度与历史验收日志 |
| `docs/plan/` | 路线图、当前里程碑、特性矩阵、benchmark、发布、部署与验收 | 未采纳却假称生效的语言语义 |

- 语言先定义应当是什么，不按实现缺口删目标；完备、高性能、可扩展并重。不要求 GC 活动堆热切换。
- 不凭文档改写宣称实现完成，不以源码存在或旧测试记录冒充本轮验证。
- 正式决定集中到 `docs/design/adrs.org`；新决定注明提议/已采纳/被替代与理由，不保留竞争的决策台账。
- 实现证据只在 `docs/plan/` 更新，区分源码存在、合同、当轮实跑与发行验证。机器统计由 `tools/project-status.sh` 生成至 `docs/plan/status.md`，不能当完成指标。
- 移动文档要迁移全部相对链接、锚点、站点路由、生成与发行工具；不保留兼容页、别名或 symlink。历史正文不抹掉，链接可随布局迁移。
- 新计划放 `docs/plan/`，不要重新创建 `docs/superpowers/` 或把进度混进 design/book 语料。

## 工作入口与状态

仓库内工作以 `docs/plan/` 的路线图、当前里程碑与参考文档为入口。选切片前确认输入设计、真实依赖、行为验收与不做事项；没有设计结论的语义问题先作决定，不让代码偶然定案。

已有 paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530`（ZIO）可用时关联原任务、更新状态与证据，避免重复建项。paca 不可用时在 `docs/plan/` 明确记录未同步，不伪造其状态，也不以访问失败阻止可执行的仓库内设计或文档工作。

## 代码与权限边界

- `langs/` 持语言内核与运行时（core/wasi）；`toolchain/` 持全部工具链（cli/zioge/mcp/lsp/pkg/plugins）；`libs/` 持统一 `package.zio` 规范的 Zio 库：唯一内置标准库 `std`（随运行时发行，按模块局部导入与 tree-shaking）与官方独立包 `rill`/`numa`/`interop`/`zdb`（不进入核心发行产物，清单与边界以 `docs/design/repository-structure.org` 为准）；`contribs/` 持可信宿主/引擎/传输/编辑器、C 嵌入 SDK 与平台探测（native/{host,js,py,proc,libzio}、tensor、platforms/esp32）、npm WASM 包（node/zio → `@use-zio/zio`）与发行打包模板（packaging/：Homebrew、Guix、pacman、nfpm）；`apps/` 持官网（site/）与过渡期只读包发现站（registry/）。学习评价、发布治理、PLC 数据和 UI 不进入 core。
- 授权由启动器/宿主给定，候选代码、库、宏和 MOP 不得自行扩大文件根、可执行文件、环境变量或其他 grants。
- fuel、deadline/取消、递归深度、进程隔离分别记账和验证，不能相互替代；不可抢占的 native 调用必须如实记录限制。
- 静止镜像与活动续体、堆回收与外部资源清理、GC 与线程安全分别设计，不互相冒充。
- agent 编排（loom 库/应用/传输适配器）是独立仓库（use-zio/loom，groiz 同模式），不属于本仓库；本仓库 `libs/` 不收领域包。

## 研究与改动影响

使用 codebase-memory 时先列项目并核对 **root_path 是当前 checkout**，不硬编码其他机器的 `/home/...` 或旧索引名。代码符号用图查询，导出符号变更前查所有调用；LSP 可用时使用其引用与重命名。索引缺失或陈旧先修复，空结果不证明安全；Markdown 不在图索引时另查文档引用。

提交前基于当前索引执行 `detect_changes`，高风险调用需核对；不得把脏树零变更当作无影响。不要覆盖用户的无关修改，不擅自提交或推送。

## 版本与合并纪律

- 版本唯一来源是 `Cargo.toml` 的 `[workspace.package] version`；当前开发基线为 `0.0.1`。普通 MR（功能、修复、文档、CI）不得改版本、npm 包版本或内部 crate 版本要求。
- 版本变更只在专门的 release MR 中进行，须写明旧→新、理由与 zioge 兼容影响；只允许 `tools/bump-version.sh <version>` 批量同步全部副本，禁止手改单个文件。
- `0.0.x` patch 需明确批准；`0.1.0`/`1.0.0` 是路线图/ADR 的里程碑决定，不能由改动量推断。每次 bump 必须更新 CHANGELOG、重建 WASM、跑 `just version-check` 与 `just verify release`，并在 release commit 上打与 workspace 完全一致的 `v<version>` tag；版本漂移是发布阻断。
- patch 升级不破坏 zioge 兼容门（`runtime_compatible` = same major.minor）；升 minor 会使旧容器不兼容，升 minor 前确认这是本意。
- 构建产物必须携带真实 git 信息（ADR-049）：部署后核对线上页脚的 commit 与刚合并的 main 头一致；`dev` 占位只允许出现在拿不到事实的场合，不允许成为部署常态。
- 合并前跑一次全量门；迭代期只跑定向合同与 smoke。

## 验证与交付

- 快速门：`just check`（fmt + lint + 快速单测，目标 < 2 min）；全量回归：`just test`；分档复跑：`just verify <profile>`（`check` / `ci` / `ci-heavy` / `wasm` / `release` / `selfhost`，产出 `target/reports/latest.{md,json}`）。全量门由 `just` recipe 统一设置 `RUST_MIN_STACK=134217728`。
- 组件构建走 `tools/build.sh core|lsp|mcp`（只编译，`-o` 可选）；装配发行树走 `tools/package.sh <component> -o DIR`（恰好一个二进制 + `manifest.json`）。性能测量用 `--profile release`，不用 debug 耗时下结论。
- 定向合同与 smoke 先按工作包选择（`just test-contract`、`just test-org-syntax` 等）。
- 文档路径迁移后运行链接检查、`tools/project-status.sh --check` 和站点构建；语法示例逐块使用 fresh CLI 验 stdout/错误。
- 站点改动构建后在真实浏览器打开对应入口并检查导航与渲染；本地验证不等于线上部署。
- 有平台/权限/工具链前置未满足则记录准确缺口，不以另一 profile 的成功替代。
- 报告只写实际运行的命令与结果；旧数字、源码推断、设计目标分别标明。

## Issue 规范

Issue 用 GitHub 表单（`.github/ISSUE_TEMPLATE/`）提交，结构固定四块：**说明**（是什么、为什么是问题——主张一句话先行，证据随后）、**场景**（谁在什么真实使用场景撞上；无用户场景的理论问题写明“仅设计洁癖”并解释为何仍值得修）、**复现**（最小步骤，期望 vs 实际；不可复现的设计主张给论据代替）、**关联**（PR/issue/设计文档链接，选填）。

- 标题保持 `[域] 一句话主张` 格式，域与 area 标签同名（如 `[harness]`、`[wp-08]`）。
- 标签两级：`type/*`（bug/feature/refactor/design/release/acceptance）+ `area/*`（core/cli/mcp/ffi/wasm/site/pkg/publish/harness）。表单默认 `type/bug`，类型与领域随内容回填。
- 历史 issue 回填只按四块重排正文与打标签，不重写事实；状态进展走评论，不追改正文。

## 代码规范与提交前本地验证（含 MCP 推送规则）

- **统一格式配置**：Rust 遵循根目录 `rustfmt.toml`（Edition 2024，`max_width = 100`，Unix LF），跨语言缩进与换行遵循 `.editorconfig`，Zio 源码以 `zio fmt --check` 为唯一格式标准，Shell 脚本须启用 `set -euo pipefail`（POSIX sh 为 `set -eu`）。
- **本地 Git Hooks**：克隆或切换工作区后执行 `just setup-hooks` 启用 `.githooks/`——`pre-commit` 在 3 秒内拦截 Rust 格式与版本漂移，`pre-push` 运行 `just verify check --fail-fast` 与 `tools/project-status.sh --check`。
- **MCP / 远程直推强制提示**：通过 GitHub MCP Server（`push_files` / `create_or_update_file`）提交会绕过本地 `.githooks/`。每次经 MCP 推送代码前，**必须先在本地完成验证（至少执行 `cargo fmt --all -- --check` 与 `just check`，改动文档/结构时补跑 `just status-check`）；若当前环境无法本地编译，必须在推送前显式提示用户先做一遍本地验证或给出对应修复命令，避免把格式/编译错误带入长时间 CI。**

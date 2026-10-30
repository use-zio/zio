<!-- codebase-memory-mcp:start -->
# Codebase Memory — Code Intelligence

This project is indexed by **codebase-memory-mcp**. Project name (the `project` arg for every tool, confirm with `list_projects`): `home-lszio-Projects-zio`. Not indexed yet? Run `index_repository({repo_path: "/home/lszio/Projects/zio"})` once, then `index_status` to confirm readiness.

> Index stale? Run `index_status({project: "home-lszio-Projects-zio"})`; re-index with `index_repository` when it reports stale — always re-index before trusting `detect_changes`.

## Always Do

- **MUST run impact before editing.** `trace_path({function_name: "<symbol>", project: "home-lszio-Projects-zio", direction: "inbound", mode: "calls", risk_labels: true})` lists callers with per-hop risk; symbol not found → `search_graph({query: "<symbol>", project})` first to get its exact `qualified_name`. Never substitute grep for graph analysis.
- **MUST analyze graph changes before committing.** `detect_changes({project: "home-lszio-Projects-zio"})`; for regression review `detect_changes({project, since: "main"})` (any ref/date works: `HEAD~5`, `v0.5.0`, `2026-01-01`). Zero `changed_files` on a dirty tree means the index didn't see the edits — re-index and re-run. A zero on a stale index is unseen, not unaffected.
- MUST warn on CRITICAL/HIGH risk from `trace_path` pre-edit; never waive a CRITICAL/HIGH finding without evidence.
- **MUST treat an unresolvable symbol as unresolved, not as safe.** A symbol missing from `search_graph` can mean the index missed it (macro expansion, dynamic dispatch, generated code). Confirm with `search_code({pattern: "<symbol>", project})` before treating it as unused or safe to change/delete.
- **MUST use the graph first for read-only questions** — callers, callees, dependencies, imports, flows: `search_graph` for symbols/concepts, `get_code_snippet` for symbol source, `trace_path` for paths, `get_architecture` for structure. Text search only when the graph comes up empty.
- Security review: `trace_path({mode: "data_flow"})` for value propagation, `mode: "cross_service"` for route/async reachability.

## Never Do

- NEVER edit a function, class, or method before graph impact analysis.
- NEVER ignore CRITICAL or HIGH risk labels from `trace_path`.
- NEVER rename symbols with find-and-replace — enumerate every reference with `search_graph` + `trace_path` first.
- NEVER commit before `detect_changes` on a fresh index.

## Skills

| Task | Read this skill file |
| --- | --- |
| Understand architecture / "How does X work?" | `.claude/skills/codebase-memory-mcp-exploring/SKILL.md` |
| Blast radius / "What breaks if I change X?" | `.claude/skills/codebase-memory-mcp-impact-analysis/SKILL.md` |
| Trace bugs / "Why is X failing?" | `.claude/skills/codebase-memory-mcp-debugging/SKILL.md` |
| Rename / extract / split / refactor | `.claude/skills/codebase-memory-mcp-refactoring/SKILL.md` |
| Tools, resources, schema reference | `.claude/skills/codebase-memory-mcp-guide/SKILL.md` |
| Index, status, projects, cleanup | `.claude/skills/codebase-memory-mcp-cli/SKILL.md` |

<!-- codebase-memory-mcp:end -->

<!-- paca:start -->
# Zio 开发流程 — paca 任务驱动

任务清单、状态与排期以 **paca zio 项目**为唯一入口（Epic：P0/P1/P2；任务：ZIO-001～029，含前置任务与验收条件；规划全文见 `docs/zio-task-list.md`，与 paca `Planning/Zio 任务清单` 互为镜像）。

- 开始工作前：从 paca 取任务（先 `xd://mcp__paca_list_tasks` / `search_tasks`），确认前置已满足、验收可验证；查不到的任务先 `create_task`（挂对应 Epic + 里程碑 tag）再动手。
- 进行中：`update_task` 置 In Progress；切片与证据记入 paca 子任务/评论（文件范围、commit、实测命令与结果、环境版本），不建本地并行清单。
- 完成：对照验收条件实跑，满足后置 Done 并附验收证据；无法实跑的目标保持待验收。
- 新需求：直接 `create_task` 入 paca，编号顺延 ZIO-0NN。
- 项目 ID：`84831034-2dfc-4d7b-8983-a2e2027d6530`（任务前缀 ZIO）。
<!-- paca:end -->

# Zio 项目规则

## 构建与验证

- 构建 CLI：`cargo build -p zio-cli`（`--release` 用于性能/长递归实验）；全量检查：`cargo test --workspace --all-features`。
- 单能力验收优先跑特性矩阵里该工作包列出的命令（`cargo test -p zio-core --test <name>`、`tools/smoke-*.sh`），不要用整套测试代替。
- 报告数字时必须同时写明构建 profile、是否 release、机器与命令；不得把历史记录当成重跑结果。

## 边界（改代码前必读）

- **语义归属**：语义在 `langs/`，组合在 `libs/`，宿主与传输适配在 `contribs/`。不要把学习评价、发布治理、任务数据集、PLC 语义或 UI 逻辑推进 core 或通用库。
- **能力方向**：宿主授权只由启动器/宿主给定（`--app-*`、grants、`FrozenModules`）；候选代码、`libs/` 库里都不许自行扩大读根、可执行文件或环境变量。
- **受限执行四本账分开记账**：fuel、deadline/取消、递归深度（`DEFAULT_RUN_DEPTH`）、进程级隔离。任何一项缺失都要在文档与验收里写成缺口，不得用另一项替代。不可抢占的 native 调用需要进程组隔离，目前未完成。
- **镜像语义**：`.zio-image` 是静态对象图 + 重新授权，不是活动调用栈快照；恢复时必须重建外部句柄并重新授权，无法重建就拒绝。
- **两个 loom**：`libs/loom/`（Zio 库）与 `contribs/native/loom/`（Rust crate）是不同层，改一处不要顺手"统一"另一处。

## 文档同步

- 能力状态只在 `docs/feature-matrix.md` 更新，按"源码存在 / 合同测试 / 当前实跑 / 发行验证"四项分别记录；架构叙述改 `docs/zio-architecture.md`。
- 不把目标写成已交付：`Planned`、`Not implemented`、`Acceptance outstanding` 这些标签要保留原样。

## 交付纪律

- 改动导出符号前用 codebase-memory 的 `search_graph` + `trace_path` 列出全部引用，不用全局替换重命名。
- 结构迁移不保留兼容别名、symlink 或空占位目录；调用方一次迁完。
- 提交前跑一次 `detect_changes`（索引过期先 re-index）；零变更但工作区脏 = 索引没见过，不是没影响。

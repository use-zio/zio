# Zio 总路线图

本文件是 `docs/plan/` 唯一的路线图活文档。此前的并行计划（architecture-reset、v0.8-program、foundation-program、implementation-baseline、work-packages、v1-core-freeze-program）已收敛：现行裁决以 [ADR-087](../design/adrs.org)（全文 [drafts/adr-087-v1-core-freeze.org](../design/drafts/adr-087-v1-core-freeze.org)）为准，旧计划全文保存在 git 历史（`5f84d33` 及之前的提交，`git show` 可查）。

当前执行状态与任务台账见 [current.md](current.md)，生成计数见 [status.md](status.md)，行为证据见 [feature-matrix.md](feature-matrix.md)。

## 版本轴

```
v0.1.0 干净首发 → v1.0 全栈生态 → v1.5 自举前置（去 Rust 重依赖）→ v2.0 完全自举（零 Rust）
```

首版版本号定为 `v0.1.0`：`0.2–0.7.5` 探索期的历史提交与旧 Release/Tag 在 M1 收尾时本地 `git bundle` 冷备份并经二次确认后清理/压缩，以干净的章程、工程框架与首版语法作为 `v0.1.0` 正式起点。

## 里程碑

| 里程碑 | 核心定位 | 关键交付 | 退出门禁 |
| --- | --- | --- | --- |
| **M0：瘦身、章程与首版语法** | 定清节奏、章程、工具链与预期语法 | 1. 语法先行：梳理 v0.1 预期语法与核心特性，落地 `docs/book/`（语言线）<br>2. 工程瘦身：合入 `feat/zio-v0.1-s1-s2` 干净基线；清理临时目录、过时脚本、`docs/plan/history/`；`contribs/tensor`、`contribs/python` 解耦出默认门禁<br>3. `justfile` 分层入口 + 单份整合报告（`target/reports/latest.{md,json}`）+ CI 对齐 | 首版语法文档定稿；`just check` < 2 min；`just report` 产出单份 MD+JSON 整合报告 |
| **M1：v0.1.0 干净首发** | 单一 VM 执行面，干净首版发布 | 1. 按 ADR-087 收尾：Phase 2 剩余 + `/` 路径声明式模块 + 包锁/FFI + 3 谓词/18 特殊形式<br>2. 语言形态统一为 VM：退场 `interpreter.rs`，收缩 `eval.rs`<br>3. 目录与模块规范落地<br>4. 历史净化：本地冷备份 → 二次确认 → 压缩 `main`、清理旧 Tag/Release、全仓版本 `0.1.0`、首发 | 全仓单一 VM 语义；历史与发布页干净；`v0.1.0` 全门禁报告全绿 |
| **M2：v1.0 全栈生态** | 生产可用 + 旗舰应用验证 | WASM 回调/SSE/WS、Postgres；`zio/datalog`·`db`·`ui`·`graph` 四大生态包；groiz/loom/server 统一版本；Notez 全栈落地 | `v1.0.0` 正式发版；Notez 桌面/Web 真实场景跑通 |
| **M3：v1.5 自举前置** | 非内核全部 Zio 化 | CLI/包管理/fmt/LSP/测试框架全 Zio 化；Runtime Micro-ABI 冻结；剥离 `zio-core` 重运行时依赖 | 除最小 VM Runtime 外工具链 100% Zio |
| **M4：v2.0 完全自举** | 脱离 Rust，独立语言 | 纯 Zio 后端代码生成（C/QBE/WASM 先行）；纯 Zio 运行时与 GC；零 Rust 引导链与 Stage-N 固定点 | 构建机无 `rustc`/`cargo` 可完成全量编译与测试 |

## 阶段依赖要点

- 内核先于生态：M1 语义冻结前不动 `libs/` 领域库与 apps 重写（apps 统一重写在 M2 / ADR-087 Phase 6）。
- 每个语言特性以字节码 VM 为唯一语义权威面；Stage-0 AST 求值器只维护自举前端所需最小子集（ADR-087 铁律 1）。
- 行为改动合同先行（红 → 绿），验收纪律见 [AGENTS.md](../../AGENTS.md)。

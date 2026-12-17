---
id: TASK-22
title: 梳理并冻结 zio-core 三层边界（Rust 最小内核 vs Zio 自举 vs FFI）
status: In Progress
assignee: []
created_date: '2026-12-16T13:25:00Z'
labels:
  - architecture
  - core
  - self-hosting
dependencies:
  - TASK-20
references:
  - docs/design/core-boundary.org
  - docs/design/repository-structure.org
  - docs/plan/special-forms-migration.md
  - langs/core/src/lib.rs
priority: high
type: task
ordinal: 220
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
在全面开发各个 Zio 库之前，先将 `zio-core`（当前约 8.5 万行 Rust）的原特性按「安全/内存不变量」「策略与编排」「外部成熟算法复用」冻结为三层边界文档（已起草初稿 `docs/design/core-boundary.org`），避免继续往 Rust 核心堆砌高层逻辑：

1. **第一层（必须留在 Rust 端 — 最小可信内核）**：
   - 18 核心特殊形式 + `handle` 保留头（`quote`/`if`/`do`/`let`/`fn`/`def`/`set!`/`function`/`flet`/`labels`/`loop`/`recur`/`defmacro`/`defsyntax`/`module`/`require`/`export`/`handler`/`handle`）
   - VM 与控制流底盘：`vm/engine.rs`、`vm/scheduler.rs`、`vm/types.rs`、`vm/wire.rs`、`barrier.rs`、`mvalues.rs`
   - 内存与词法卫生：`gc.rs`、`value.rs`、`sexp.rs`、`span.rs`、`env.rs`、`hygiene.rs`、`error.rs`
   - ZOS 底层机制：`zos/{object,class,gf,slot_type,apply}.rs`、`builtins/zos_access.rs`（含 `ClassVersion` 与分派缓存失效，补齐 `class-revision`/`instance-revision` 只读原语）
   - 基础类型与数值/缓冲/集合原语：`builtins/{numeric,buffer,strings,symbols,collections,predicates,types,time,concurrency,scheduler}.rs`
   - 能力与宿主安全边界：`context.rs`、`vfs.rs`、`hostio.rs`、`hostnet.rs`、`hostproc.rs`、`io.rs`、`cffi.rs` 与 `contribs/native/c-embed`
2. **第二层（上移到 Zio 自身实现）**：
   - 43 个非核心特殊形式（详见 TASK-8）与 Stage-0 AST 生产面退场（`interpreter.rs` + `eval.rs`）
   - `zioge` 镜像编排与清单校验（`image/*` 174 KB，仅留 `heap-snapshot`/`heap-restore` 原语）
   - 代码格式化（`fmt.rs` 43 KB）、文档与内省查询（`builtins/query*.rs` + `doc.rs` 79 KB）
   - JSON 编解码（`builtins/json.rs`，纯 Zio 实现）
   - 打包/实验/测试框架（`bundle.rs` + `experiment.rs` + `harness.rs` + `builtins/package.rs` 141 KB）与高阶集合派生函数（`hof.rs`）
3. **第三层（剥离出 `zio-core`，走 FFI / 宿主 Provider）**：
   - `archive.rs` / `archive_tar.rs`（`zip`/`tar`/`flate2`）经统一压缩 Effect/Protocol 按平台绑定（Native C-FFI/Rust、Browser `CompressionStream`、ESP32 裁剪）
   - 未来重算法库（加密/TLS、SQLite/Postgres、正则、BLAS/Tensor）统一走粗粒度 Buffer FFI/Provider
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 起草 `docs/design/core-boundary.org` 三层边界规范初稿，逐模块明确「留 Rust / 迁 Zio / 走 FFI」归属
- [ ] #2 审阅冻结每个上移模块在 Rust 内核侧所需保留的最小原语清单（含 ZOS 修订反射原语）
- [ ] #3 `AGENTS.md` 与 `docs/design/repository-structure.org` 同步引用该边界，禁止新高层编排继续写入 `zio-core`
<!-- AC:END -->

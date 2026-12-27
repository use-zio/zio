# TASK-31 实证记录：ADR-027 原语、ZBW2 自举与 FFI

- **分支与基线**：`docs/adr-027-backlog`（远端头 `41444e545eff2e374442faa31c95592bf6912390`，设计基线 `8a0da97c5f`）
- **记录日期**：2026-12-27
- **执行环境**：Linux x86_64 Desktop Native（`rustc 1.100.1` / `cargo 1.100.1` / `python3 3.11.2`）

---

## 1. 分阶段改动与可复现合同证据

| 验收项 | 交付范围与主要文件 | 复现命令 | 实测结果（Desktop Native） |
|---|---|---|---|
| **AC #1–#3** 词汇边界与字节原语 | `langs/core/src/value.rs`（`Bytes`/`ByteView`/`ByteBuilder`，保持 `size_of::<Value>() == 16`）、`langs/core/src/builtins/buffer.rs`（`size`/`capacity`/`view`/`copy`/`copy!`/`fill!`/`append!`/`decode`/`encode!`/`index-of`/`checksum` + `buffer->string` 零拷贝可读扩展）、`langs/core/src/builtins/collections.rs`、`langs/core/assets/std/core.zio`（`with-buffer` 宏）、`langs/core/tests/byte_operations_contract.rs`、Book Ch.1/Ch.7/Reference 5 例转正 | `cargo test --locked -p zio-core --test contracts byte_operations_contract -- --nocapture` | **7 passed / 0 failed** |
| **AC #4** ZBW2 纯 Zio 自举 | `libs/std/src/zbw2.zio` + `libs/std/package.zio`（`ZBW-Value`、`STRING_POOL`、`ZBW-Container` 写侧/校验/辅助段裁剪、`ZBW-Frame` 流式分帧编排）、`langs/core/tests/zbw2_bootstrap_contract.rs` | `cargo test --locked -p zio-core --test contracts zbw2_bootstrap_contract -- --nocapture` 和 `cargo test --locked -p zio-zbw` | `zbw2_bootstrap_contract` **1 passed / 0 failed**（含黄金向量、纯 Zio ↔ Rust 逐字节确定性容器往返与段裁剪、帧往返与流式编排、fail-closed 矩阵）；`zio-zbw` **9 passed / 0 failed** |
| **AC #5** 有界流、时钟、邮箱与隔离任务 | `libs/std/src/io.zio`（`read-into!`/`write-chunk`/`finish`、短写不重提 `write-all`、`StreamReadInto`/`StreamWriteFrom`/`StreamFinish`）、`libs/std/src/tasks.zio`（`Mailbox`、`with-tasks`、`:isolation :vm` 拒绝父闭包与活动句柄、单次终态取消）、`langs/core/tests/effects_tasks_contract.rs`、Book Ch.3 2 例转正 | `cargo test --locked -p zio-core --test contracts effects_tasks_contract -- --nocapture` | **1 passed / 0 failed** |
| **AC #6** 外语清单、撤权、共享内存租约与锁定 Python 进程 | `libs/std/src/foreign.zio`（`ForeignEffect`/`ForeignOpen`/`ForeignCall`、`validate-manifest`、目标 Profile 裁剪、`with-foreign-session`、调用时撤权、`map-memory` 与物理借用保护）、`langs/core/tests/ffi_process_zbw2_contract.rs`（真实 `python3 -I -S -u` ZBW-Frame 进程往返/拆帧/粘包/句柄代际复用/迟到释放/崩溃） | `cargo test --locked -p zio-core --test contracts ffi_process_zbw2_contract -- --nocapture` | **2 passed / 0 failed**（真实 Python 3 进程生命周期 + `std/foreign` 清单/撤权/内存租约合同） |
| **Book 可执行语料** | `docs/book/01-lexical-values-collections.org`（3 例）、`docs/book/03-control-effects-errors.org`（2 例）、`docs/book/07-vm-artifacts-roadmap.org`（1 例）、`docs/book/language-reference.org`（1 例），共 **7 例**从 `skip planned` 转正为可执行 `stdout`/`stderr` | `cargo test --locked -p zio-lang --no-default-features --features host-platform --test org_syntax_contract -- org_corpus --nocapture` | 待执行 350 例（`stdout 303 / stderr 47`），**347 passed / 3 failed**（7 例新增全部通过；3 例失败为关闭默认 `js` feature 导致的既有 QuickJS 用例，完整保留如下） |
| **格式与文档检查** | 全仓 Rust 代码与内建 docstring | `cargo fmt --all -- --check`、`cargo test --locked -p zio-core --test contracts docstring_contract -- --nocapture` | `cargo fmt` **通过**；`docstring_contract` **14 passed / 0 failed** |

---

## 2. 保留的失败记录（本轮未掩盖）

1. **`org_corpus` 在 `--no-default-features --features host-platform` 下的 3 个既有失败**（因未启用 `js` QuickJS feature）：
   - `apps/site/content/concepts/v1/zh/modules-and-capabilities.org:34`（期望 `true`，实际 `false`）
   - `apps/site/content/concepts/v1/en/modules-and-capabilities.org:34`（期望 `true`，实际 `false`）
   - `docs/book/06-ffi-sandbox-shapes.org:125`（缺 `:js` tag handler，报 `tag-not-assembled`）
2. **Clippy 既有告警**：`cargo clippy -p zio-core` 在未触及的既有文件（`loader.rs`/`convert.rs`/`unwind.rs`/`scheduler.rs` 等）存在 19 条既有告警；本任务新增/修改文件 0 新增告警。

---

## 3. 目标平台与性能证据矩阵

| 目标平台 | 状态 | 说明与待补验证命令 |
|---|---|---|
| **Desktop Native (Linux x86_64)** | 已验证（无 `js` feature 的 `org_corpus` 3 项既有失败已记录） | 需在带 QuickJS 默认 feature 的环境补跑完整 `just test-org-syntax org_corpus --nocapture` 与 `just status-check` |
| **WASM / WASI** | **未验证** | 本环境未编译 `wasm32-unknown-unknown` / `wasm32-wasip1` 目标；待在具备 wasm 工具链的环境验证 `zio-zbw` 与 `langs/wasi` |
| **ESP32 / MCU** | **未验证** | 320 KB RAM 约束、Flash XIP（`0x0008 EXEC_WORDS`）、DMA 固定缓冲池与峰值内存/每块复制量/跨界次数基准尚未在设备端实测 |

---

## 4. 尚未满足条件（未标为完成）

1. **默认 feature（含 `js`）全量 `just test-org-syntax org_corpus` 与 `just status-check`** 需在完整本地/CI 宿主复跑确认 0 失败。
2. **WASM/WASI 与 ESP32/MCU 实测**及 **16 KiB 短写/ZBW2 编解码吞吐与峰值内存基准测量** 尚未运行。
3. **远端推送**：因 `langs/core/assets/std/core.wire.json`（~1.1 MB）与 `core.zbw1.b64`（~310 KB）超过 MCP 单次内联推送体积限制，需在本地应用补丁并执行 `rebuild_stdlib_artifacts` 后 `git push`。
4. **Book 中仍保留 `skip planned` 的 12 例**（含 `#!py`/`#!c`/`#!zig`/`#!js` 语法级 `require` 声明与 `with-foreign-session` 语法糖、M1 后的 TCP/ParkEffect 提案等）尚未转正，留待后续阶段对接包声明与编译器解析。

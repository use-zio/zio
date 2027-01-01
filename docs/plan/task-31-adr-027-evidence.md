# TASK-31 实证记录：ADR-027 原语、ZBW2 自举与 FFI

- **当前工作分支与基线**：`feat/task-31-adr-027-ffi-zbw2`（基线 `origin/main` / `9ea5f3f5e7daca64369d48fdaaf5f4664182c8fe`，即 PR #114 合并后的主线；历史前置基线 `feat/zbw2-crate-and-p0-fixes` / `d813ddf14d6c75dcbe979920c0374f2ae725fb64`、`docs/adr-027-backlog` / `059892b` / `41444e545eff2e374442faa31c95592bf6912390`）
- **记录日期**：2026-12-27（§1–§4 的合同证据）；§5 为 2027-01-01 的复跑补记
- **执行环境**：Linux x86_64 Desktop Native（`rustc 1.100.1` / `cargo 1.100.1` / `python3 3.11.2`；§1–§4 的记录环境含真实 `pandas`/`numpy`/`pyarrow`，§5 复跑环境仅含 `numpy 1.24.2`，`pandas`/`pyarrow` 缺失，见 §5 末尾说明）

---

## 1. 分阶段改动与可复现合同证据（TASK-31.1 – TASK-31.8）

| 子任务 / 验收项 | 交付范围与主要文件 | 复现命令 | 实测结果（Desktop Native） |
|---|---|---|---|
| **TASK-31.1** PR 114 门禁与 ZBW2 可信装载 | 修复 `langs/core/src/vm/loader.rs` Clippy 告警与 `langs/core/tests/self_hosting.rs` `E0308`；对齐 `langs/zbw/src/lib.rs` `DecodeLimits::default()` 与 ZBW1 上限；加固 `wire_zbw2/mod.rs`、`bundle_zbw2.rs`、`image/zbw2.rs`（`abi_epoch`/`payload_kind`/`HAS_EXEC_WORDS`/不适用关键节 fail-closed、预分配上限、共享 `STRING_POOL` 预算、大 Buffer 独立字节预算） | `cargo test --locked -p zio-zbw`；`cargo test --locked -p zio-core --lib zbw2` | `zio-zbw` **9 passed / 0 failed**；`zio-core --lib zbw2` **14 passed / 0 failed**；本次修改文件 `cargo clippy` **0 新增告警** |
| **TASK-31.2** 构建区预分配、别名逃逸与镜像可变性 | `langs/core/src/value.rs`、`langs/core/src/builtins/buffer.rs`（`ByteBuilderCell` 惰性分配 + 可失败 `try_new`/`try_reserve`）；`langs/core/assets/std/core.zio`、`libs/std/src/tasks.zio`、`libs/std/src/foreign.zio`（卫生 gensym 内部 owner，防别名逃逸）；`langs/core/src/image/{mod,wire,restore}.rs`（`GraphKey::Bytes` / `"bytes"` 保持 `Value::Bytes` 不可变）；本地已重建 Prelude 产物并验过 `prelude_artifact` | `cargo test --locked -p zio-core --test contracts byte_operations_contract -- --nocapture`；`cargo test --locked -p zio-core --test contracts prelude_artifact -- --nocapture` | `byte_operations_contract` **10 passed / 0 failed**；`prelude_artifact` **4 passed / 0 failed (1 ignored)** |
| **TASK-31.3** 真实模块 ZBW2 互读、裁剪与编译固定点 | `langs/zbw/src/{varint,value}.rs`、`langs/core/src/vm/wire_zbw2/{mod,value}.rs`、`libs/std/src/zbw2.zio`、`langs/core/tests/zbw2_bootstrap_contract.rs`（Frame 拒 `DAG_CONST_REF`、Map/Set 规范字节序排序与严格升序去重校验、DottedList 拒 `head_count == 0`、DAG 前向/自引用拒绝、真实编译模块纯 Zio 写出 → `ModuleArtifact::from_wire_zbw2` 装载执行 → 字节完全一致固定点；`prune-container` 实测 `original=687B → pruned=577B, retained_payload=458B`，注释修正为 `O(retained_bytes)`） | `cargo test --locked -p zio-core --test contracts zbw2_bootstrap_contract -- --nocapture` | **1 passed / 0 failed** |
| **TASK-31.4** 流回退递归与写端终态 | `libs/std/src/io.zio`、`langs/core/tests/effects_tasks_contract.rs`（解除 `IOStream` `write-chunk` ↔ `write-all` 互递归；全流实现 `io--ensure-writable` 与 `finish` 写端终态） | `cargo test --locked -p zio-core --test contracts task31_4_stream_no_mutual_recursion_and_write_terminal_state -- --nocapture` | **1 passed / 0 failed** |
| **TASK-31.5** 真实任务调度、独立 VM 和有界邮箱 | `langs/core/src/builtins/concurrency.rs`（真实 `vm--run-isolated`）、`libs/std/src/tasks.zio`（真实 `future-call`/`deref`、邮箱头裁剪 `retained == 0`、`:timeout-ms`、单次可重入取消清理）、`langs/core/tests/effects_tasks_contract.rs` | `cargo test --locked -p zio-core --test contracts ac5_streams_tasks_isolation_and_mailbox_contract -- --nocapture` | **1 passed / 0 failed** |
| **TASK-31.6** 真实宿主授权约束 | `langs/core/src/builtins/foreign.rs`、`langs/core/src/builtins/mod.rs`、`libs/std/src/foreign.zio`、`langs/core/tests/ffi_process_zbw2_contract.rs`（不可伪造宿主令牌、启动器能力上限、真实 `sha2::Sha256` 锁定产物校验、ZBW2 `FFI_MANIFEST (0x0007)` 校验、导出/ABI/所有权校验、失败路径 `committed-calls == 0`、可选绑定撤权保留函数名） | `cargo test --locked -p zio-core --test contracts ffi_process_zbw2_contract -- --nocapture` | **2 passed / 0 failed** |
| **TASK-31.7** 共享映射、只读访问与租约收割 | `langs/core/src/value.rs`（`SharedMemoryLease` / `ByteSource::SharedLease`）、`langs/core/src/builtins/{buffer,foreign}.rs`、`libs/std/src/foreign.zio`、`langs/core/tests/ffi_process_zbw2_contract.rs`（零拷贝只读共享视图、提供者写入对视图可见而显式副本不变、只读视图与派生别名拒写、对齐/越界/GPU 设备不兼容与显式复制、物理借用钉住阻止回收直到访问结束） | `cargo test --locked -p zio-core --test contracts ffi_process_zbw2_contract -- --nocapture` | **2 passed / 0 failed** |
| **TASK-31.8** 锁定 Python 环境与生产 ZBW2 会话 | `langs/core/src/lib.rs`（重导出 `pub use zio_zbw;`）、`contribs/native/py/src/{lib,zbw2_session}.rs`、`contribs/native/py/tests/zbw2_session_contract.rs`（锁定 `python3 -I -S -u --site-dir` 生产 Worker、`HELLO`/`HELLO_ACK`、环境摘要校验、真实 `pandas.DataFrame` `ForeignHandle`、真实 64B 对齐 8 KiB `mmap` `ShmView`、逐字节拆包/粘包/背压/乱序/取消竞态/代际复用/迟到释放/崩溃重启不自动重放/0 泄漏） | `cargo test --locked -p zio-py --test zbw2_session_contract -- --nocapture` | **1 passed / 0 failed (0.44s)** |
| **格式与文档检查** | 全仓 Rust 代码与内建 docstring | `cargo fmt --all -- --check`、`cargo test --locked -p zio-core --test contracts docstring_contract -- --nocapture` | `cargo fmt` **通过**；`docstring_contract` **14 passed / 0 failed** |

---

## 2. 保留的既有失败与告警记录（未掩盖）

1. **`org_corpus` 先前在无 `js` feature 下的 3 个既有失败，本轮已在默认 feature 下复跑确认消解**：
   - `apps/site/content/concepts/v1/zh/modules-and-capabilities.org:34`
   - `apps/site/content/concepts/v1/en/modules-and-capabilities.org:34`
   - `docs/book/06-ffi-sandbox-shapes.org:125`

   本轮实测（默认 feature，含 `js-engine`）：`cargo test --locked -p zio-lang --test org_syntax_contract -- org_corpus --nocapture` → **1 passed / 0 failed（121.10 s）**，统计为「110 个 .org，409 个 zio/lisp 源块，待执行 350（stdout 303 / stderr 47），skip 59 条 {fragment: 12, host: 35, planned: 12}，违例文件 0」。即上述 3 处失败系无 `js` feature 时的引擎缺失所致，在默认 QuickJS feature 宿主环境下全部通过，不再列为遗留失败。
2. **Clippy 既有告警**：`cargo clippy -p zio-core` 在本次未触及的既有文件（`vm/convert.rs`、`vm/engine/unwind.rs`、`builtins/scheduler.rs`、`error.rs`、`reader/lexer.rs`、`reader/mod.rs`、`span.rs`、`special/control.rs`）存在 10 条既有告警；本次新增/修改文件 **0 新增告警**。本轮全仓 `cargo clippy --locked --workspace --all-targets -- -D warnings`（含 35 条既有告警的 `-A` 允许列表）通过。

---

## 3. 目标平台与性能证据矩阵

| 目标平台 | 状态 | 说明与待补验证命令 |
|---|---|---|
| **Desktop Native (Linux x86_64)** | **合同已通过（TASK-31.1–31.8）** | 默认 feature 下 `org_corpus` 已复跑通过（见 §2.1）；`just status-check` 因本机授权根目录权限受限无法在仓库根执行，已用等价的 `/tmp` 脚本执行路径核对（渲染值与 `docs/plan/status.md` 完全一致），详见 §5；尚缺 16 KiB 短写/ZBW2 吞吐与峰值内存基准 |
| **WASM / WASI** | **未验证** | 沙箱仅安装 `x86_64-unknown-linux-gnu` target，未安装 `wasm32-unknown-unknown` / `wasm32-wasip1` 工具链 |
| **ESP32 / MCU** | **未验证** | 无 ESP32 目标硬件与交叉编译工具链，320 KB RAM、Flash XIP（`0x0008 EXEC_WORDS`）与 DMA 固定缓冲池尚未在设备端实测 |

---

## 4. 尚未满足条件（TASK-31 与 TASK-31.9 保留 In Progress）

1. **`just status-check` 需在仓库根目录直接跑通**：本机因目录 ACL（上层属主 `nobody`、本层仅 `--x` 穿越）导致 zio CLI 无法解析授权根，报 `capability-denied: open authorized path: Permission denied (os error 13)`；该报错在**未含本次改动的基线二进制**上同样出现，属环境限制而非本次改动。需在权限正常的 checkout 上补跑 `just status-check` 作为发布前证据。
2. **WASM/WASI 与 ESP32/MCU 实测**及 **16 KiB 短写/ZBW2 编解码吞吐、峰值内存、每块复制量与跨界次数基准** 尚未在目标平台运行。
3. **Prelude 产物与远端同步**：`langs/core/assets/std/core.wire.json`（~1.1 MB）与 `core.zbw1.b64`（~317 KB）超过 MCP 内联体积限制，需在本地重建（`cd langs/core/assets/std && cargo run -p zio-lang -- compile core.zio -o core.wire.json` 并同步 `core.zbw1.b64`）后 `git push` 至 `feat/task-31-adr-027-ffi-zbw2` 并核验对应 PR CI。
4. **Book 中仍保留 `skip planned` 的语法级 `#!py`/`#!c`/`#!zig`/`#!js` `require` 示例**需在后续接入编译器语法解析后转正。

---

## 5. 本轮实跑命令与结果（2027-01-01，Desktop Native）

| 命令 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 通过（exit 0） |
| `bash tools/bump-version.sh --check` | `version 0.1.0-rc.3 is in sync across Cargo.toml and contribs/node/zio/package.json` |
| `cargo clippy --locked --workspace --all-targets -- -D warnings`（含 35 条既有告警的 `-A` 允许列表） | 通过（exit 0） |
| `cargo test --locked --workspace --all-features --lib` | 通过（exit 0） |
| `cargo test --locked -p zio-core --test contracts` | **1820 passed / 0 failed / 1 ignored（828.15 s）** |
| `cargo test --locked -p zio-py --test zbw2_session_contract -- --nocapture` | **1 passed / 0 failed（0.04 s）** |
| `cargo test --locked -p zio-core --test self_hosting` | 3 passed / 0 failed / 2 ignored（slow 门需 `--release -- --ignored` 显式跑） |
| `cargo test --locked -p zio-lang --test org_syntax_contract -- org_corpus --nocapture` | **1 passed / 0 failed（121.10 s）** |
| `cp tools/zio/project-status.zio /tmp/ps.zio && printf '2752\n228\n' \| ./target/debug/zio /tmp/ps.zio` | 渲染结果与 `docs/plan/status.md` 完全一致（diff 无差异） |

说明：本机 `python3` 环境具备 `numpy 1.24.2`，但 **`pandas` 与 `pyarrow` 均未安装**，故 `zbw2_session_contract` 走的是无 pandas 的降级分支，真实 `pandas.DataFrame` 作为 `ForeignHandle` 的路径未在本机验证。

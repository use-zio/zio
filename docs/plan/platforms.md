# 平台与目标矩阵

本文件回答一个问题：**同一份语言核心，在哪个目标上以什么前提构建、哪部分语言面缺席、产物边界在哪**。裁决不在这里重复——profile 语义见 [14 章 R-PROF-01..06](../design/spec/14-profiles.org)，ESP32 双轨路线见 [ADR-076](../design/adrs.org#adr-076)，值表示与栈/续体的目标约束见 [ADR-077](../design/adrs.org#adr-077)、[ADR-079](../design/adrs.org#adr-079)，实现状态见[特性矩阵](feature-matrix.md)的 ESP32 行与发行形态行。

**状态口径**：本文件只登记**可复现的构建事实**。四个目标中前三个是已交付的构建形态；ESP32 是**仅编译可行性线**，不是已支持硬件——[R-PROF-06](../design/spec/14-profiles.org) 明文禁止把它写成已支持 target，在板载实跑记录出现前本文件的 ESP32 行保持 `Planned / feasibility unproven`。

## 1. 目标矩阵（可测试）

| 目标 | 构建前提 | 语言核心面 | 可选适配器 | IO profile | 通过判据 |
| --- | --- | --- | --- | --- | --- |
| **native host**（Linux x86_64/aarch64、macOS aarch64） | 预编译 std，stable 工具链 | 全部（reader/求值/VM/字节码/ZOS/模块/错误） | `host/`、`proc/`、`py/`（sidecar）、`rs/`、native QuickJS `js/`，按 [CapabilitySet](../design/spec/14-profiles.org) 授权 | host：真实文件/进程/网络，经 CLI 或嵌入方授权（R-FFI-05/06） | `just check`、`just test`；发行形态 `zio build --target native`（R-PROF-03） |
| **browser** `wasm32-unknown-unknown` | `rustup target add wasm32-unknown-unknown`，`--features wasm` | 同上（同一 crates 源，无第二套语义） | `js/` 浏览器族（`js-sys`/`web-sys`，globalThis 直通）；`host/`、`proc/`、`py/`、native QuickJS 缺席（R-PROF-04） | browser：内存 `IoHost`，无宿主文件系统；DOM/事件面经 `js/` | `just build-wasm`、`just test-wasm`；`zio build --target browser`（A01） |
| **wasi** `wasm32-wasip1` | `rustup target add wasm32-wasip1` | 同上 | **无**适配器：WASI-imports-only，browser-only 头符号（`js/eval`、`globalThis` 等）构建期拒绝（R-PROF-04） | wasi：仅 WASI imports；preopen **且** `--grant` 才可读写 | `cargo build -p zio-wasi --target wasm32-wasip1 --release`；`zio build --target wasm-wasi` 产出单 `.wasm`（A02） |
| **esp32** `riscv32imc-esp-espidf` | tier-3 目标：nightly + `rust-src` + `-Zbuild-std`，riscv32-esp-elf 工具链与 `ldproxy`；elf/上板另需 ESP-IDF SDK | 核心面按定义可编译（`zio-core` rlib）；**QEMU 上已用最小 AST 上下文求值固定程序** | **无**：无 `host/`、`proc/`、`py/`、`js/`、无 stdlib 自举编译器（精简 profile，ADR-076 决定 2） | firmware：无 std 适配器；IO 由嵌入应用提供 `IoHost`；当前示例走默认 `StdIoHost` | 见 §4 的编译门与 QEMU 记录；**无实板判据，不宣称已支持硬件** |

矩阵的「语言核心面」一列是**同一份源码**，不是四份实现：reader、值域、求值器、字节码 VM、ZOS 与错误形状由全仓合同套件钉住（[特性矩阵](feature-matrix.md)），目标差异只在依赖、cfg 分支与可选适配器上。

## 2. 语言面：核心 vs 可选适配器

| 层 | 内容 | 存在于哪些目标 | 纪律 |
| --- | --- | --- | --- |
| 核心（standard/core） | reader、值域与数值塔、求值器、字节码 VM、ZOS、模块、错误/条件 | 四目标全有（espidf 为最小 AST 运行面） | 语义面唯一，实现锚点与合同见[特性矩阵](feature-matrix.md)；目标差异不得改变可观察语义（ADR-077 条文 1） |
| 可选适配器 | `host/`（宿主平台/张量）、`proc/`（子进程）、`py/`（Python sidecar）、`js/`（浏览器族 + native QuickJS）、`rs/` 回调面 | 只有 native host 全量；browser 仅 `js/`；wasi/espidf 无 | 适配器 crate 不进入核心依赖；缺席以类型化错误呈现（R-PROF-05），构建期可判的差异在构建期拒绝 |
| 能力与预算 | CapabilitySet 六位 + fuel/duration/output/depth 四类预算 | 四目标同一集合（espidf 已在 QEMU 设 fuel/depth） | R-PROF-01；宿主永不自授权 |

适配器的归属是 crate 边界而不是语言开关：`contribs/native/host`、`contribs/native/proc`、`contribs/native/py`、`contribs/native/js` 各自在 `Cargo.toml` 里声明自己能构建的目标；`zio-core` 不依赖其中任何一个。

## 3. IO profile 映射

| profile | `IoHost` 实现 | 文件 | 进程/网络 | 说明 |
| --- | --- | --- | --- | --- |
| host | CLI/嵌入方注入的真实宿主 | 经 `FileRead`/`FileWrite` 能力位 | `ProcessSpawn`／`Network` 位 | `BufferIoHost` 供测试与沙箱；能力不足走 `capability-denied` |
| browser | 内存/桥接 | 无宿主 FS | 经浏览器 API（`js/`） | 单页会话；不假装有文件系统 |
| wasi | WASI imports | preopen 目录 **且** `--grant` | WASI socket 面（如提供） | WASI 模块读不到自身，payload 必须编译进模块（R-PROF-03） |
| firmware（espidf） | 嵌入应用自备 | — | — | 本仓库今天不提供适配器；无适配器即无 IO 语言面，不是「降级成空实现」 |

## 4. ESP32 编译门与 QEMU 运行

补丁面（均已落地在本仓库）：

- `langs/core/Cargo.toml`：`stacker` 只在 `not(any(wasm32, espidf))` 上依赖（ESP-IDF newlib 没有 `mmap`/`mprotect`）；`portable-atomic`（`critical-section` 后端）只在 `target_os = "espidf"` 上依赖，补上 riscv32imc 缺失的 `AtomicU64`。
- `langs/core/src/eval.rs`：栈段增长器（`stacker::maybe_grow`、红区/段常量）在 wasm32 与 espidf 上关闭，改走**显式深度上限**（与 wasm32 同款路径，R-PROF-01 的 `depth` 预算）。
- 核心所有 64 位序列号/计数器：espidf 用 `portable_atomic::AtomicU64`，其余目标仍是 `std::sync::atomic::AtomicU64`（布局与指令不变）。
- 工具链侧**不是本仓库的改动**：libc 0.2.191 改了 espidf `stat` 字段名而上游 std 未跟，`riscv32imc-esp-espidf` 的 build-std 需要对 nightly `rust-src` 打补丁；每次升级 nightly 要重打，根因应上游报 issue（细节存档于 [ESP32 里程碑 A 报告](../design/drafts/esp32-milestone-a.md) §2.2/§4D）。

构建命令（与 [`.cargo/config.toml`](../../.cargo/config.toml) 的注释一致）：

```bash
PATH="$HOME/.cargo/bin:$RISCV32_ESP_ELF/bin:$PATH" \
  cargo +nightly build -p zio-core \
    --target riscv32imc-esp-espidf \
    -Zbuild-std=std,panic_abort
```

通过判据（全部可在无硬件机器上判定）：

1. 命令退出码 0，产物含 `target/riscv32imc-esp-espidf/**/libzio_core.rlib`；`cdylib` 被丢弃的 warning 属预期（rlib 保留）。
2. `cargo tree -p zio-core --target riscv32imc-esp-espidf` 中**没有** `stacker`/`psm`，`portable-atomic` 与 `critical-section` 出现。
3. 同一提交在 host 上 `cargo metadata --format-version 1` 无未使用字段/冗余 homepage warning，`just check` 保持绿——编译门不得以 host 回归为代价。

**已知硬件限制（不是已测结论，是待测边界）**：

- ESP32-C3 无 PSRAM：按 ADR-076 决定 2 的精简 profile，QEMU 实测通用堆约 198 KiB；完整 `language_context`（stdlib + 自举编译器）启动时分配 196,608 字节失败。板载运行必须走最小 AST 上下文，或换带 PSRAM 的板。
- 堆余量/碎片、Flash 占用、计时与 HID 均**未在实板测**：debug rlib 约 63 MB 带 debuginfo；release + `opt-level="z"` + `panic_abort` 的 QEMU 镜像约 1.3 MB app bin，放在 2.9 MB factory 分区。
- 未完成：实板 flash/运行。下面的 QEMU 记录不是硬件支持声明，也不宣称硬实时或 MCU 上自举。

### 4.1 QEMU 实跑记录（2026-12-09）

镜像 [`apps/esp32`](../../apps/esp32) 用 ESP-IDF 5.5、nightly `rust-src`、`riscv32-esp-elf` 16.2 构建，QEMU 为 Espressif `qemu-system-riscv32`（`-M esp32c3`）。构建/镜像步骤见 [`apps/esp32/README.md`](../../apps/esp32/README.md)。

实测启动日志（4 MB flash、`partitions.csv` 的 2.9 MB factory 分区）：

```
ZIO-ESP32 boot
3
ZIO-ESP32 result: nil
ZIO-ESP32 ok
```

- `zio-core` 交叉编译 rlib 成功（`tar` 在 espidf 上被 target-gate 掉，因为 `tar`→`filetime` 需要 newlib 没有的 `utimensat`）。
- 镜像使用 `EvalContext` + `builtins::setup_env` 求值固定程序，不加载 stdlib/编译器；求值放在独立 32 KiB 栈任务中。ESP-IDF main task 默认 3,584 字节栈不足以承载 AST 求值器。
- 这是 QEMU 仿真证据，不是实板证据；实板仍需 `espflash`/串口记录。

## 5. 产物分层：核心 vs 工具

| 层 | 产物 | 依赖边界 | 目标 |
| --- | --- | --- | --- |
| 语言核心 | `zio-core` rlib/cdylib；浏览器 WASM 引擎；`zio-wasi` runtime（payload 编译进模块） | `zio-core` 不依赖任何 CLI/LSP/MCP crate | 四目标 |
| 工具（host-only） | `zio` CLI（REPL/`build`/包管理）、`zio-lsp`、`zio-mcp`、站点与安装器 | 可以依赖核心；核心不得反向依赖 | native host |

可判定的边界：`cargo tree -p zio-core` 不出现 `zio-cli`/`zio-lsp`/`zio-mcp`；固件/浏览器/WASI 产物只装配核心层，工具层不进入这些产物（发行树的分层见[发行](release.md)，安装入口见[部署](deployment.md)）。工作区版本是单一来源；引擎与站点版本一致性由 `just release-consistency` 检查。

## 6. 验证清单

| 检查 | 命令 | 期望 |
| --- | --- | --- |
| manifest 干净 | `cargo metadata --format-version 1 > /dev/null` | 无未使用 workspace 字段、无冗余 homepage |
| host 全量 | `just check`、`just test` | 全绿 |
| browser | `just build-wasm`、`just test-wasm` | 产物版本身份一致 |
| wasi | `cargo build -p zio-wasi --target wasm32-wasip1 --release` | 退出码 0 |
| ESP32 编译门 | §4 命令 + `cargo tree` 判据 | rlib 产出且无 `stacker`/`std AtomicU64` |
| ESP32 QEMU | [`apps/esp32/README.md`](../../apps/esp32/README.md) 的构建/镜像/QEMU 命令 | 串口出现 `ZIO-ESP32 boot` 与 `3`；实板另计 |

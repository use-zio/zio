# 平台与目标矩阵

本文件回答一个问题：**同一份语言核心，在哪个目标上以什么前提构建、哪部分语言面缺席、产物边界在哪**。裁决不在这里重复——profile 语义见 [14 章 R-PROF-01..06](../design/spec/14-profiles.org)，ESP32 双轨路线见 [ADR-076](../design/adrs.org#adr-076)，值表示与栈/续体的目标约束见 [ADR-077](../design/adrs.org#adr-077)、[ADR-079](../design/adrs.org#adr-079)，实现状态见[特性矩阵](feature-matrix.md)的 ESP32 行与发行形态行。

**状态口径**：本文件只登记**可复现的构建事实**。四个目标中前三个是已交付的构建形态；ESP32 是**仅编译可行性线**，不是已支持硬件——[R-PROF-06](../design/spec/14-profiles.org) 明文禁止把它写成已支持 target，在板载实跑记录出现前本文件的 ESP32 行保持 `Planned / feasibility unproven`。

**证据要求（按平台分别成立，不互相替代）**：首版必达只承诺一个具名 Native 目标（默认 Linux x86_64）的完整链；macOS/Windows Native、Browser WASM、WASI 属于**按项声明的发行门**——要宣称某个平台，就必须在该平台本轮构建与实跑，不能以 Linux 的成功替代，并给出「无源码、无原缓存」的产物证据（[roadmap.md §4](roadmap.md#4-首版最小工程闭环必达链)）。WASI 的产物产出已由 [ADR-118](../design/adrs.org#adr-118) 改为预构建模板注入（安装树无 checkout 可构建），但宣称 WASI 仍须在目标平台从发行归档复跑运行时证据。

## 1. 目标矩阵（可测试）

| 目标 | 构建前提 | 语言核心面 | 可选适配器 | IO profile | 通过判据 |
| --- | --- | --- | --- | --- | --- |
| **native host**（Linux x86_64/aarch64、macOS aarch64） | 预编译 std，stable 工具链 | 全部（reader/求值/VM/字节码/ZOS/模块/错误） | `host/`、`proc/`、`py/`（sidecar）、`rs/`、native QuickJS `js/`，按 [CapabilitySet](../design/spec/14-profiles.org) 授权 | host：真实文件/进程/网络，经 CLI 或嵌入方授权（R-FFI-05/06） | `just check`、`just test`；发行形态 `zio build --target native`（R-PROF-03） |
| **browser** `wasm32-unknown-unknown` | `rustup target add wasm32-unknown-unknown`，`--features wasm` | 同上（同一 crates 源，无第二套语义） | `js/` 浏览器族（`js-sys`/`web-sys`，globalThis 直通）；`host/`、`proc/`、`py/`、native QuickJS 缺席（R-PROF-04） | browser：内存 `IoHost`，无宿主文件系统；DOM/事件面经 `js/` | `just build-wasm`、`just test-wasm`；`zio build --target browser`（A01） |
| **wasi** `wasm32-wasip1` | `rustup target add wasm32-wasip1` | 同上 | **无**适配器：WASI-imports-only，browser-only 头符号（`js/eval`、`globalThis` 等）构建期拒绝（R-PROF-04） | wasi：仅 WASI imports；preopen **且** `--grant` 才可读写 | `cargo build -p zio-wasi --target wasm32-wasip1 --release`；`zio build --target wasm-wasi` 产出单 `.wasm`（A02） |
| **esp32** `riscv32imc-esp-espidf` | tier-3 目标：nightly + `rust-src` + `-Zbuild-std`，riscv32-esp-elf 工具链与 `ldproxy`；elf/上板另需 ESP-IDF SDK | 核心面按定义可编译（`zio-core` rlib）；历史纯算术 wire 固件在 QEMU boot 成功（与 host/WASM 同一条 VM），当前共享 fixture 固件 QEMU boot 失败（见 §4.1.2） | **无**：无 `host/`、`proc/`、`py/`、`js/`、无 stdlib 自举编译器（精简 profile，ADR-076 决定 2） | firmware：无 std 适配器；IO 由嵌入应用提供 `IoHost`；当前示例走默认 `StdIoHost` | 见 §4 的编译门与 QEMU 记录；**无实板判据，不宣称已支持硬件** |

矩阵的「语言核心面」一列是**同一份源码**，不是四份实现：reader、值域、求值器、字节码 VM、ZOS 与错误形状由全仓合同套件钉住（[特性矩阵](feature-matrix.md)），目标差异只在依赖、cfg 分支与可选适配器上。

## 2. 语言面：核心 vs 可选适配器

| 层 | 内容 | 存在于哪些目标 | 纪律 |
| --- | --- | --- | --- |
| 核心（standard/core） | reader、值域与数值塔、求值器、字节码 VM、ZOS、模块、错误/条件 | 四目标全有（espidf 执行 wire 字节码，同一条 VM） | 语义面唯一，实现锚点与合同见[特性矩阵](feature-matrix.md)；目标差异不得改变可观察语义（ADR-077 条文 1） |
| 可选适配器 | `host/`（宿主平台/张量）、`proc/`（子进程）、`py/`（Python sidecar）、`js/`（浏览器族 + native QuickJS）、`rs/` 回调面 | 只有 native host 全量；browser 仅 `js/`；wasi/espidf 无 | 适配器 crate 不进入核心依赖；缺席以类型化错误呈现（R-PROF-05），构建期可判的差异在构建期拒绝 |
| 能力与预算 | CapabilitySet 六位 + fuel/duration/output/depth 四类预算 | 四目标同一集合（espidf 已在 QEMU 设 fuel/depth） | R-PROF-01；宿主永不自授权 |

适配器的归属是 crate 边界而不是语言开关：`contribs/native/host`、`contribs/native/proc`、`contribs/native/py`、`contribs/native/js` 各自在 `Cargo.toml` 里声明自己能构建的目标；`zio-core` 不依赖其中任何一个。

## 3. IO profile 映射

| profile | `IoHost` 实现 | 文件 | 进程/网络 | 说明 |
| --- | --- | --- | --- | --- |
| host | CLI/嵌入方注入的真实宿主 | 经 `FileRead`/`FileWrite` 能力位 | `ProcessSpawn`／`Network` 位 | `BufferIoHost` 供测试与沙箱；能力不足走 `capability-denied` |
| browser | 内存/桥接 | 无宿主 FS | 经浏览器 API（`js/`） | 单页会话；不假装有文件系统 |
| wasi | WASI imports | preopen 目录 **且** `--grant` | WASI socket 面（如提供） | WASI 模块读不到自身；payload 由 `zio build` 注入预构建 runtime 模板（ADR-118） |
| firmware（espidf） | 嵌入应用自备 | — | — | 本仓库今天不提供适配器；无适配器即无 IO 语言面，不是「降级成空实现」 |

WASI 文件权限依赖运行时对 preview1 descriptor-relative `path_open` 的 nofollow 语义。Wasmtime 29.0.1 已验证 preopen 与 `--grant` 双门、符号链接拒绝、文本与字节读写，以及声明式打包模块的 `FileStream` 往返。Node/uvwasi 的实测未满足同一权限合同。命令与适用范围见 [M1 首轮验收记录](current.md#m1-首轮推进2026-12-11)。
WASI 的**产物产出**由 [ADR-118](../design/adrs.org#adr-118) 解决：`zio build --target wasm-wasi` 从安装树 `share/zio/wasi/zio-wasi-template.wasm` 取预构建模板并注入 payload（无 checkout/cargo）。2026-12-15 Linux x86_64 的 `bundle_contract` 20 项通过（含无 checkout/cargo 安装树构建与分配后 payload 完整性），Node preview1 烟测通过；本机无 wasmtime，Wasmtime 权限合同未复跑。WASI 仍按项未宣称，宣称前须从发行归档在目标平台复跑运行时权限与实跑。

同一 Wasmtime 版本也实跑了无模块头的 `zio.io` 随制品打包，以及递归建目录、原子写、改名双端授权和删文件。记录见 [M1 用户入口复验](current.md#用户入口复验)。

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

1. 命令退出码 0，产物含 `target/riscv32imc-esp-espidf/**/libzio_core.rlib`；manifest 只声明 rlib，无 crate-type warning。
2. `cargo tree -p zio-core --target riscv32imc-esp-espidf` 中**没有** `stacker`/`psm`，`portable-atomic` 与 `critical-section` 出现。
3. 同一提交在 host 上 `cargo metadata --format-version 1` 无未使用字段/冗余 homepage warning，`just check` 保持绿——编译门不得以 host 回归为代价。

**已知硬件限制（不是已测结论，是待测边界）**：

- ESP32-C3 无 PSRAM：按 ADR-076 决定 2 的精简 profile，QEMU 实测通用堆约 198 KiB；完整 `language_context`（stdlib + 自举编译器）启动时分配 196,608 字节失败。板载运行走精简上下文（core builtins + 同一条 VM 执行 wire 字节码），或换带 PSRAM 的板。
- 堆余量/碎片、Flash 占用、计时与 HID 均**未在实板测**：debug rlib 约 63 MB 带 debuginfo；release + `opt-level="z"` + `panic_abort` 的 QEMU 镜像约 1.3 MB app bin，放进内置 `partitions_singleapp_large.csv` 的 1500K（1.5 MiB）factory 分区。
- 未完成：实板 flash/运行。下面的 QEMU 记录不是硬件支持声明，也不宣称硬实时或 MCU 上自举。

### 4.1 固件运行记录

记录分两段：**历史 QEMU boot**（纯算术版固件）与**当前共享 fixture 验收**
（native/WASM 已实测；QEMU 已重跑——fixture 固件 boot 即失败，未通过）。两条记录不混用。

#### 4.1.1 历史：纯算术固件的两次 QEMU boot（2026-12-09）

同一轮里有两个先后形态的纯算术固件，各自在 QEMU 启动成功；两者都只
覆盖算术，不覆盖宏展开与 effect/`resume`，也都不代表当前共享 fixture
固件（其 QEMU 记录见 §4.1.2：boot 即失败）。

1. **AST 求值版**（最早）：固件用 `EvalContext` +
   `builtins::setup_env` 直接求值 `(println (+ 1 2))`——该路径后被
   字节码裁决取代。串口：`ZIO-ESP32 boot` / `3` /
   `ZIO-ESP32 result: nil` / `ZIO-ESP32 ok`。
2. **wire/VM 版**（同日，字节码裁决落地后）：固件改为嵌入
   `build.rs` 主机预编译的 522 字节 wire 模块（`esp-app.zio`，
   `(println (+ 1 2))`），`deserialize_module` + `execute_module` 在
   同一条 VM 上执行；串口输出与上面四行相同。串口日志当时存于
   `/tmp/zio-esp32-qemu-bytecode.log`，该 /tmp 环境（含 ESP-IDF、
   QEMU 与日志）后被清走——输出以上面记录为准。

两轮都是 QEMU 仿真证据，不是实板证据。

#### 4.1.2 当前：共享 fixture 验收（native/WASM 实测）

当前固件执行**主机侧 `build.rs` 预编译的 wire 字节码**（见
[`contribs/platforms/esp32/build.rs`](../../contribs/platforms/esp32/build.rs)）：`zio-core` 以
build-dependency 在主机上把共享 fixture [`fixture.zio`](../../contribs/platforms/esp32/fixture.zio)
编译成规范 wire JSON 写入 `OUT_DIR`（构建产物，不提交），固件
`deserialize_module` 还原后经 `execute_module` 在与 host/WASM 相同的
VM 上运行。设备不读源码、不做宏展开、不用 `eval::eval_in_context`；
运行时上下文只带 stdout 权威。这是 profile 能力取舍，不是平台方言。

单一制品与逐字节等价（`contribs/platforms/esp32/acceptance.sh` 可复跑）：

- 制品 sha256：`877cd41e9bfd82aef3bba58743bebdc2c323cf176533d51d0e5f0088b4a31679`
  （3737 字节；`zio compile fixture.zio` 与 `build.rs` 同名同源码同
  编译调用，实测逐字节相同；重复编译逐次一致）。
- native bundle（`zio build --target native` + 运行）：stdout 精确为
  `3` / `:macro-ok` / `:macro-ok` / `42`。
- WASM（`apps/site/public/wasm` 引擎，`ZioSession.run_bundle`，Node
  `initSync`）：同四行输出 + `WASM-RESULT: nil`。该引擎构建产物若早于
  当前核心源码，最终验收须用新重建的引擎重跑（由协调方持有）。
- fixture 含三段 VM 路径：算术+stdout、主机期宏展开（wire 只含展开后
  字节码）、运行期 effect `perform`/`handle`/`resume`。这只证明 fixture
  覆盖面，**不宣称 profile 全对等**。
- VM 任务当前配置 32 KiB 独立栈——这是配置值，不是实测的 VM 最小需求。

**QEMU 结果（如实记录，不虚报）**：2026-12-09 已用恢复的 ESP-IDF v5.5
与 Espressif `qemu-system-riscv32` 重跑 fixture 版固件，命令与
[`contribs/platforms/esp32/README.md`](../../contribs/platforms/esp32/README.md)「QEMU 手动流程」
一致（`timeout 120 qemu-system-riscv32 -M esp32c3 -nographic
-drive file=/tmp/zio-esp32-flash.bin,if=mtd,format=raw`；串口日志
`/tmp/zio-esp-accept.fK21JE/qemu-serial.log`）。boot marker
`ZIO-ESP32 boot` 出现后立即 `memory allocation of 4624 bytes failed`、
abort/reboot，在 fixture 输出之前——**未通过**。原因不做超出观察
阶段的归因。ESP32 因此仍未验证、不受支持，被有意推迟；实板记录
仍缺（脚本本身是 host+WASM 专用，不含 QEMU 步）。

这是 native/WASM 的跨平台证据，不是实板证据；实板仍需 `espflash`/串口
记录。

## 5. 产物分层：核心 vs 工具

| 层 | 产物 | 依赖边界 | 目标 |
| --- | --- | --- | --- |
| 语言核心 | `zio-core` rlib；浏览器 WASM 引擎（`cargo rustc --crate-type cdylib` 单独产出）；`zio-wasi` runtime（payload 编译进模块） | `zio-core` 不依赖任何 CLI/LSP/MCP crate | 四目标 |
| 工具（host-only） | `zio` CLI（REPL/`build`/包管理）、`zio-lsp`、`zio-mcp`、站点与安装器 | 可以依赖核心；核心不得反向依赖 | native host |
| 嵌入（host-only） | `zio-c-embed`：`include/zio.h` + `lib/libzio_embed.a`（ADR-094 的版本化 C ABI） | 链接核心；外部宿主不依赖 CLI/LSP/MCP；首版可下载发行（[current.md §8 R3](current.md#8-已知风险登记)） | native host |

可判定的边界：`cargo tree -p zio-core` 不出现 `zio-lang`/`zio-lsp`/`zio-mcp`；固件/浏览器/WASI 产物只装配核心层，工具层不进入这些产物（发行树的分层见[发行](release.md)，安装入口见[部署](deployment.md)）。工作区版本是单一来源；引擎与站点版本一致性由 `just release-consistency` 检查。

## 6. 验证清单

| 检查 | 命令 | 期望 |
| --- | --- | --- |
| manifest 干净 | `cargo metadata --format-version 1 > /dev/null` | 无未使用 workspace 字段、无冗余 homepage |
| host 全量 | `just check`、`just test` | 全绿 |
| browser | `just build-wasm`、`just test-wasm` | 产物版本身份一致 |
| wasi | `cargo build -p zio-wasi --target wasm32-wasip1 --release` | 退出码 0 |
| ESP32 编译门 | §4 命令 + `cargo tree` 判据 | rlib 产出且无 `stacker`/`std AtomicU64` |
| ESP32 跨平台 fixture | `contribs/platforms/esp32/acceptance.sh`（native + WASM；QEMU 步在 `IDF_PATH`/QEMU 就绪时自动跑） | 逐字节同一 wire；native/WASM stdout 精确匹配；QEMU 串口含 `ZIO-ESP32 boot`…`ok`（未就绪时明确 SKIPPED，不虚报） |
| 验收工程（发行树） | `cargo test -p zio-lang --test acceptance_projects`（release 装配，源码见 [current.md §8 R7](current.md#8-已知风险登记)） | 必达为 cli-tool（及 C SDK demo）；service/interop 是声明项，宣称对应能力时才计入；候选归档实跑记录见 [current.md §9](current.md#9-验收与基准) |
| 嵌入 SDK 发行 | `tools/package.sh c-embed -o DIR` + 打包树上的 `cc` demo | `include/zio.h` + `lib/libzio_embed.a` + manifest 齐全，demo 全项 PASS；随核心 `v*` 发行附带为独立目标归档前只算本地装配（不新增标签族）。发行口径见 [current.md §8 R3](current.md#8-已知风险登记) |

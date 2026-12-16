# ESP32 里程碑 A：zio-core 交叉编译报告（存档）

> 状态：**里程碑 A 达成**——`zio-core` 可作为 rlib 为 `riscv32imc-esp-espidf`（ESP32-C3）编译通过。
> 尚未达成：elf、QEMU、上板；仅缺 ESP-IDF SDK（约 1.5GB）。
>
> 本文件是 2026-11-27 调研代理的原始报告存档，用于保留**唯一一次**跑通所需的环境与补丁细节；
> 报告里的 `zio-core` 补丁（Cargo.toml gate、`eval.rs` cfg、`AtomicU64`→`portable-atomic`）
> **尚未合入仓库**：它们在 CI 里无法验证（espidf 是 tier-3，需自行 build-std 并给工具链 rust-src
> 打补丁），合入需单独一次带验证的改动。合入清单见报告第 4 节，注意 `patches/cargo.diff`
> 里解除 workspace 继承的改动是 /tmp 副本特有，不要带。
>
> 工具链侧的 std 补丁（libc 0.2.191 把 espidf `stat` 字段改成 timespec 命名，上游 std 未跟上）
> 不是本仓库的问题，应上游报 issue；每次 nightly 升级要重打。

# ESP32 里程碑 A 推进报告（2026-11-27 13:33–14:40）

## 1. 环境盘点表

| 工具 | 状态 | 版本/路径 |
|---|---|---|
| rustup stable | ✅ | 1.100.0 (0ef1bc38 2026-11-09)，默认工具链 |
| rustup nightly | ✅ | 1.102.0-nightly (6c709eb42 2026-11-25)，rust-src 组件已就绪（上一轮已装） |
| ESP target prebuilt | ❌ 不存在 | `rustup target list` 中已**完全没有**任何 esp 条目；espidf 系是 tier-3，只能 build-std |
| ldproxy | ✅（本就有） | `~/.cargo/bin/ldproxy` 0.3.5（PATH 未含 ~/.cargo/bin，需 export） |
| riscv32-esp-elf-gcc | ✅（本轮下载） | crosstool-NG esp-16.2.0_20261109 (gcc 16.2.0)，155MB xz，解压在 `/tmp/esp32-m1/tools/riscv32-esp-elf/` |
| ESP-IDF SDK | ❌ 未装（约 1.5GB，超出本轮预算） | 第 3 步 elf 需要 |
| QEMU (espressif) | ❌ 未装 | 依赖 elf，未推进 |
| cmake/ninja/git | ✅ | cmake 4.5.1 / ninja / git 2.56.1 |
| espup 0.19.0 | 已下载 `/tmp/esp32-m1/espup` | **对 riscv32 无用**：v0.19 起只管 Xtensa fork 工具链；RISC-V 走上游 nightly build-std 即可 |

上一轮"今天机器上可能已有"的工具链残留：**全部不存在**（本轮从零搭起）。

## 2. 实际执行序列与关键结果（错误原文）

### 2.1 复现并根因定位上一轮的 libc 阻塞点
```
cargo +nightly build --target riscv32imc-esp-espidf   # build-std
error[E0609]: no field `st_mtime` on type `libc::stat`
  --> ~/.rustup/.../library/std/src/sys/fs/unix.rs:595:35
error[E0609]: no field `st_atime` ... unix.rs:635
error[E0609]: no field `st_atime` ... os/espidf/fs.rs:89, 95, 101
error: could not compile `std` (lib) due to 5 previous errors
```
**根因（比上一轮的猜测更进一步）**：
- libc 0.2.191（近期发布）把 espidf 的 `stat` 字段从 `st_atime/st_mtime/st_ctime`（time_t+spare 布局）改成 `st_atim/st_mtim/st_ctim`（timespec）：`~/.cargo/registry/src/*/libc-0.2.191/src/unix/newlib/mod.rs:359-361`。
- rust-lang/rust 的 std（本机 nightly 1.102.0-nightly **且 master 分支**）仍在按旧字段名访问 —— 纯 tier-3 上游脱节 bug，无 cfg 开关可绕。
- **libc pin 死路**：`library/std/Cargo.toml:36` 声明 `libc = { version = "0.2.191", public = true }`，pin 到 0.2.186 会被 cargo 静默重解析回 0.2.191（实测验证过）。

### 2.2 解法：给工具链 rust-src 打 5 处补丁（详见 patches/std-espidf-fix.readme.txt）
- `library/std/src/sys/fs/unix.rs`：espidf/vita 分支的 `modified()/accessed()` 改读 `st_mtim.tv_sec/.tv_nsec`、`st_atim.tv_sec/.tv_nsec`（同布局同语义）。
- `library/std/src/os/espidf/fs.rs`：`st_atime/st_atime_nsec/st_mtime/st_mtime_nsec/st_ctime/st_ctime_nsec` 6 个访问器改读 timespec 字段。
- 副作用：lock 恢复原样（备份在 `/tmp/esp32-m1/library-Cargo.lock.bak`）；重装 nightly 即可回滚。

### 2.3 第二个阻塞（zio-core 侧，预期内）
```
error[E0425]: cannot find value `PROT_NONE` in crate `libc`   # stacker 0.1.25
error[E0425]: cannot find value `MAP_PRIVATE` / `MAP_ANON` / `MAP_FAILED` ...
error[E0425]: cannot find function `mprotect` in crate `libc`
error: could not compile `stacker` (lib) due to 7 previous errors
```
stacker/psm 用 mmap/mprotect 切栈段，ESP-IDF 的 newlib 没有 mmap —— zio-core 需要把 stacker gate 扩到 espidf（同 wasm32 fallback）。

### 2.4 第三个阻塞（zio-core 侧，任务清单里预言的）
```
error[E0432]: unresolved import `std::sync::atomic::AtomicU64`
  --> src/vm/types.rs:4:5
```
riscv32imc（ESP32-C3）无 A 扩展，std 不提供 AtomicU64（AtomicU8 存在）。zio-core 有 24 处 AtomicU64、9 个文件，全是序列号/计数器用途 → 用 `portable-atomic 1.15` 机械替换。

### 2.5 最终编译证据（✅ 里程碑核心）
```
$ cd /tmp/esp32-m1/core-check && PATH=/tmp/esp32-m1/tools/riscv32-esp-elf/bin:$PATH cargo +nightly build
   Compiling portable-atomic v1.15.0
   Compiling zio-core v0.7.3 (/tmp/esp32-m1/zio-core-work)
   Compiling core-check v0.1.0
warning: dropping unsupported crate type `cdylib` for target `riscv32imc-esp-espidf`   # 正常，rlib 保留
error: linking with `ldproxy` failed ...   # 仅剩 core-check bin 链接失败（见 2.6）
```
产物：
- `target/riscv32imc-esp-espidf/debug/build/zio-core/*/out/libzio_core.rlib`（53,986,774 字节，ar archive）
- 同名 `.rmeta` 3,791,618 字节

同时验证补丁版 zio-core 在 **host x86_64** `cargo +stable check --no-default-features` 通过（不破坏常规构建）。

### 2.6 elf 链接（第 3 步）为什么没走完
```
thread 'main' panicked at ldproxy-0.3.5/src/main.rs:44:13:
Cannot locate argument '--ldproxy-linker <linker>'
```
ldproxy 只有在 esp-idf-sys 的 build 脚本注入 `--ldproxy-linker` 参数时才能工作；没有 ESP-IDF SDK（~1.5GB）就编不了 esp-idf-sys。这不是配置问题，是缺件。app 骨架已备好（见 §5）。

## 3. 是否产出 .rlib / elf
- ✅ `libzio_core.rlib`（riscv32imc-esp-espidf，debug）：`/tmp/esp32-m1/core-check/target/riscv32imc-esp-espidf/debug/build/zio-core/1ea09c3248994faa/out/libzio_core.rlib`
- ❌ elf：需 ESP-IDF SDK 后用 §5 的 espidf-app 工程一键构建。

## 4. 精确下游修复清单（给 lead 的 patch，均未写入仓库）

### A. `langs/core/Cargo.toml`（1 处）
- 行 43：`[target.'cfg(not(target_arch = "wasm32"))'.dependencies]` → `[target.'cfg(not(any(target_arch = "wasm32", target_os = "espidf")))'.dependencies]`
- `[dependencies]` 段新增：`portable-atomic = "1"`
- diff：`/tmp/esp32-m1/patches/cargo.diff`（其中 version/edition 等解除 workspace 继承的部分是 /tmp 副本特有的，**合入仓库时不要带**，只取 portable-atomic 与 target 段两处）

### B. `langs/core/src/eval.rs`（4 处 gate）
- 行 317、319：`#[cfg(not(target_arch = "wasm32"))]` → `#[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]`（EVAL_RED_ZONE / EVAL_STACK_SEGMENT 常量）
- 行 676：stacker 分支同上扩展
- 行 685：`#[cfg(target_arch = "wasm32")]` → `#[cfg(any(target_arch = "wasm32", target_os = "espidf"))]`（fallback：ESP32 上依赖 EVAL 栈深上限而非栈段增长——既有 wasm 行为，`VM` 侧 scheduler.rs:126 已有同样模式）
- diff：`/tmp/esp32-m1/patches/eval.diff`

### C. AtomicU64 → portable_atomic（9 文件 24 处，纯机械）
- `src/env.rs:4,14,21`、`src/gc.rs:47,59`、`src/harness.rs:19,287,832`、`src/observer.rs:31,150-171,425`、`src/wasm.rs:115`、`src/experiment.rs:38,234`、`src/vm/engine.rs:547,554`、`src/vm/types.rs:4,105`、`src/builtins/numeric.rs:1862`
- 规则：`use std::sync::atomic::AtomicU64` → `use portable_atomic::AtomicU64`；联合 use 拆两行；全限定路径 `std::sync::atomic::AtomicU64` → `portable_atomic::AtomicU64`
- diff：`/tmp/esp32-m1/patches/atomic.diff`
- 备注：portable-atomic 在 espidf 走 critical-section 后端（esp-idf 已提供实现），host/wasm 行为不变；建议上游补丁照此合入，另可考虑在 `Cargo.toml` 注释里写明原因（riscv32imc 无 A 扩展）

### D. 工具链侧（非仓库）：std espidf stat 补丁
- 内容见 `/tmp/esp32-m1/patches/std-espidf-fix.readme.txt`（3 文件 5 处，含回滚方法）
- **这暴露了生态级风险**：rust-lang/rust master 也未修；每次 nightly 升级都要重打，直到上游修复或 libc 恢复兼容。建议后续给 rust-lang/rust 报 issue（espidf stat 字段名 vs libc 0.2.191）。

## 5. 下一步最小代价路径
1. **装 ESP-IDF**（唯一缺件，~1.5GB/15-30 分钟）：`mkdir -p ~/esp && git clone -b v5.5 --recursive https://github.com/espressif/esp-idf.git ~/esp/esp-idf && ~/esp/esp-idf/install.sh riscv32`（或用 esp-idf-sys 的 ESD_IDF_GITHUB 子模块模式自动拉）。
2. 用现成骨架 `/tmp/esp32-m1/espidf-app/`（main.rs 已调 `language_context(ModuleRoots::empty())` + `eval_source(&ctx, "esp32", "(println (+ 1 2))")`，.cargo/config 已配 build-std+ldproxy；依赖版本已校准为当前最新：esp-idf-svc 0.54 / esp-idf-hal 0.48 / embuild 0.33）：`PATH=/tmp/esp32-m1/tools/riscv32-esp-elf/bin:$PATH cargo +nightly build --release` 出 elf。
3. QEMU 跑：`pip install esptool && git clone https://github.com/espressif/qemu.git`（或下 release 的 qemu-riscv32-espressif 二进制）`qemu-system-riscv32 -M esp32c3 -nographic -kernel zio_esp32_app.bin`；上板则买 **ESP32-C3-DevKitM-1**（~¥30，4MB flash）或 S3 N8R8（PSRAM，符合 RAM 估算要求），`cargo install espflash && espflash flash --monitor`。
4. 内存余量提醒：debug 构建的 std+zio-core rlib 54MB 是带 debuginfo 的；release + opt-level="z" + panic_abort 后实际链接尺寸预计 1-2MB 量级，4MB flash 起步可用；C3 无 PSRAM，跑 evaluator 需要按 wasm32 同款栈深上限。

## 6. 结论
**里程碑 A 今天推进到：「zio-core 已能作为 rlib 为 ESP32-C3 target (riscv32imc-esp-espidf) 编译成功」——上一轮的 std/libc 硬阻塞已用工具链补丁打通，zio-core 侧 2 个 gate（stacker/mmap、AtomicU64）已定位并给出可直接合入的 diff；elf+QEMU+上板只差一次 ESP-IDF 安装（全部骨架与命令已备好）。**

## 附：本轮边界遵守情况
- 仓库零改动：`git status` 的 220 个脏文件全部是 2026-11-26（昨天）已存在的他人改动，本会话（今日 13:33 起）对仓库无任何写入；无 git 操作。
- 写入范围：/tmp/esp32-m1（工作区+产物）、~/.cargo（ldproxy 已存在未动）、~/.rustup（rust-src 组件在上一轮已装；本轮只打了 3 个 std 源文件补丁 + 恢复原样的 lock，重装 nightly 即回滚）。
- 下载量：155MB（GCC）+ 少量 crates；未超 500MB 门槛。

## 2026-12-09 续：ELF 与 QEMU 启动

里程碑 A 的「只差 ESP-IDF」已补齐。ESP-IDF v5.5、nightly `rust-src`、
riscv32-esp-elf 16.2 与 Espressif QEMU 安装后，仓库内新增
[`contribs/platforms/esp32`](../../../contribs/platforms/esp32)，不再依赖旧 `/tmp` 骨架：

- `zio-core` debug rlib：63 MB（含 debuginfo），`riscv32imc-esp-espidf`。
- `contribs/platforms/esp32` release ELF：约 2.4 MB；`esptool.py elf2image` app bin 约
  1.3 MB，放入 4 MB flash 的 factory 分区（内置 `partitions_singleapp_large.csv`，
  1500K = 1.5 MiB；早前记录误写为 2.9 MB，已更正）。
- QEMU 命令：
  `qemu-system-riscv32 -M esp32c3 -nographic -drive file=<flash.bin>,if=mtd,format=raw`。
- 实测串口：

```
ZIO-ESP32 boot
3
ZIO-ESP32 result: nil
ZIO-ESP32 ok
```

关键运行期发现：

1. 完整 `bootstrap::language_context` 在 C3 约 198 KiB 通用堆上分配
   196,608 字节失败；改为 `EvalContext` + `builtins::setup_env` 的最小
   AST 上下文，不加载 stdlib/编译器，固定程序可完成求值。
2. ESP-IDF main task 默认 3,584 字节栈承载不了 AST 求值器；示例把求值
   放到独立 32 KiB 栈任务，主任务只保留串口与 keep-alive。
3. `tar` 在 espidf 上被 target-gate 掉：`tar` 依赖 `filetime`，后者调用
   newlib 没有的 `utimensat`；固件不需要打包面。

这是 QEMU 仿真证据，不是实板证据。仍需 ESP32-C3（4 MB flash）实板
`espflash`/串口记录；带 PSRAM 的 S3 是完整 context 的后续验证目标。

## 附：ESP32 的 VM 同一性设计（设计注记）

本文件以上各节是历史调研档案，保留当时的事实与措辞；其中「最小 AST
上下文求值」的路径设计**已被取代**。现行设计裁决：**每个平台执行同一
份 VM/字节码**，ESP32 不再有独立的 AST 求值器路径：

- 固件构建面：`build.rs` 以 `zio-core` build-dependency 在主机侧把共享
  fixture（见 [`contribs/platforms/esp32/fixture.zio`](../../../contribs/platforms/esp32/fixture.zio)）
  经完整编译器编译成规范 wire JSON，原子写入 `OUT_DIR`——构建产物，
  不提交生成物；主机编译失败即固件构建失败。构建脚本不需要 ESP 硬件
  或网络。
- 固件运行面：`include_str!` 嵌入 wire JSON，`deserialize_module` 还原
  后在 `EvalContext` + `builtins::setup_env` 的精简上下文上
  `execute_module` 执行。设备不读源码、不宏展开、不用
  `eval::eval_in_context`；运行时源码求值/编译器是 **profile 能力**，
  不是平台方言——设备只是不装配该 profile。
- 跨平台验收面：native 与 WASM 消费逐字节相同的 wire，由
  [`contribs/platforms/esp32/acceptance.sh`](../../../contribs/platforms/esp32/acceptance.sh)
  固定；QEMU/实板记录只进 [平台矩阵 §4.1](../../plan/platforms.md)，
  本文件不再承载运行台账。

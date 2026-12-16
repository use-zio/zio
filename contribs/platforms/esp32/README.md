# Zio ESP32-C3 platform target probe

在 ESP32-C3 上启动 `zio-core`，在**同一条字节码 VM**上执行一个预编译模块。
固件不带源码路径：`build.rs` 在主机侧用完整编译器（`zio-core` 以
build-dependency 进入构建）把共享 fixture [`fixture.zio`](fixture.zio)
（主机期宏展开 + 运行期 effect/`resume` + 算术）编译成规范 wire JSON
写入 `OUT_DIR`，固件 `include_str!` 嵌入该 JSON，设备上经
`deserialize_module` 还原、`execute_module` 执行——与 host CLI、WASM
引擎走的是同一条 VM 路径。`zio compile fixture.zio` 与本构建脚本
（同名同源码，同 `compile_source` + `serialize_module` 调用）可产出
逐字节相同的 wire——验收时以 `cmp` 实测为准，实测 digest 记录在
[平台矩阵 §4.1](../../../docs/plan/platforms.md)。串口应输出：

```
ZIO-ESP32 boot
3
:macro-ok
:macro-ok
42
ZIO-ESP32 result: nil
ZIO-ESP32 ok
```


## 边界

- 运行时是 ADR-076 决定 2 的精简 profile：`EvalContext` + 核心 builtins，
  **不加载 stdlib 与自举编译器**。板载 C3 约 200 KiB 通用堆，完整
  `language_context` 在启动时分配 192 KiB 的 reader/token 缓冲失败。
  运行时源码求值与编译器是 **profile 能力，不是平台方言**：设备执行的
  wire 字节码与 host/WASM 完全同一份 VM 语义，只是这台设备不装配源码求值面。
  运行记录与状态口径见 [平台矩阵 §4.1](../../../docs/plan/platforms.md)；
  本文件不承载实测状态。
- VM 任务当前配置 32 KiB 独立栈（历史轮实测 main task 默认 3,584 字节
  承载不了当时的 AST 求值器）。这是**当前配置值**，不是实测的 VM 最小
  栈需求。
- 镜像按 4 MB flash、ESP-IDF 内置 `partitions_singleapp_large.csv`
  （1500K factory）构建；`sdkconfig.defaults` 选择该表，仓库不维护自定义
  `partitions.csv`。
- 构建脚本在主机侧编译 fixture 并生成 wire JSON（构建产物，**不入库**）：
  只需主机 cargo，不需要 ESP 硬件，也不需要网络；主机编译失败会让
  固件构建直接失败，不存在陈旧模块。

## 验收

### 主机 + WASM（一条命令，失败即退出）

```bash
contribs/platforms/esp32/acceptance.sh
```

`zio compile fixture.zio` 产出唯一制品并记录 sha256；native bundle 与
WASM（`ZioSession.run_bundle`，Node `initSync`）各跑同一份 wire 并
diff 精确 stdout（CRLF 归一）。任一前置缺失（CLI、WASM 引擎）直接
FAIL，不静默跳过。产物（含 digest）默认在 `/tmp/zio-esp32-acceptance/`。

### QEMU 手动流程

脚本**不含** QEMU 步。2026-12-09 一次 QEMU fixture boot（ESP-IDF v5.5，
串口日志 `/tmp/zio-esp-accept.fK21JE/qemu-serial.log`）显示
`ZIO-ESP32 boot` 后紧跟 `memory allocation of 4624 bytes failed`、
abort/reboot，未走到 fixture 输出：fixture 固件在 QEMU 上当前失败。
ESP32 仍未验证、不受支持，被有意推迟；不做超出观察阶段的归因。
下面流程留作本机复跑证据：从**仓库根目录**按下面顺序执行，每步都
有断言；构建+比对放在子 shell 里，后续镜像命令的
`contribs/platforms/esp32/target` 相对路径回到仓库根才成立：

```bash
export PATH="$RISCV32_ESP_ELF/bin:$HOME/.cargo/bin:$PATH"
. "$IDF_PATH/export.sh"

# 1-2. 构建固件并逐字节比对（子 shell：进 contribs/platforms/esp32，出来仍在仓库根）。
(
  cd contribs/platforms/esp32
  touch fixture.zio   # 保证本次构建确实重跑 build.rs 并生成新 wire
  CARGO_TARGET_DIR="$PWD/target" cargo +nightly build --release -Zbuild-std=std,panic_abort

  # 从**本次构建**取 build.rs 的 OUT_DIR 产物，与 zio compile 的制品
  # 逐字节比对（必须在 boot 前完成）。
  ../../../target/release/zio compile fixture.zio -o /tmp/fixture.zioc
  WIRE=$(find target -path '*build/zio-esp32-*/out/esp_app_module.json' -newer fixture.zio | head -1)
  [ -n "$WIRE" ] || { echo "no fresh build.rs wire found"; exit 1; }
  cmp /tmp/fixture.zioc "$WIRE"
)

# 3. 镜像与启动（esptool/merge_bin 命令见下文「生成可启动镜像」）。
#    有界运行：timeout 显式收尾（程序执行完阻塞在 keepalive，退出码
#    124 属预期）；Ctrl-C 亦可。
timeout 120 qemu-system-riscv32 -M esp32c3 -nographic \
  -drive file=/tmp/zio-esp32-flash.bin,if=mtd,format=raw \
  | tee /tmp/qemu-serial.log || true

# 4. 全量 stdout 断言（CRLF 归一后七行按序精确匹配）。
tr -d '\r' < /tmp/qemu-serial.log \
  | grep -aA6 '^ZIO-ESP32 boot' | head -7 \
  | diff - <(printf '%s\n' 'ZIO-ESP32 boot' 3 :macro-ok :macro-ok 42 \
      'ZIO-ESP32 result: nil' 'ZIO-ESP32 ok')
```

## 前置

- nightly Rust + `rust-src`
- `riscv32-esp-elf` 工具链、`ldproxy`
- ESP-IDF 5.x，`IDF_PATH` 指向其 checkout
- Espressif QEMU（`qemu-system-riscv32 -M esp32c3`）用于仿真

## 构建

```bash
export PATH="$RISCV32_ESP_ELF/bin:$HOME/.cargo/bin:$PATH"
. "$IDF_PATH/export.sh"
cd contribs/platforms/esp32
CARGO_TARGET_DIR="$PWD/target" \
  cargo +nightly build --release -Zbuild-std=std,panic_abort
cd ../../..
```

产物：`contribs/platforms/esp32/target/riscv32imc-esp-espidf/release/zio-esp32`。

## 生成可启动镜像

`elf2image` 直接读取这次构建的 ELF；不要复用可能过期的
`libespidf.bin`（增量重链接不会自动重跑 esp-idf-sys 的打包步骤）。

```bash
ELF="contribs/platforms/esp32/target/riscv32imc-esp-espidf/release/zio-esp32"
esptool.py --chip esp32c3 elf2image \
  --flash_mode dio --flash_freq 80m --flash_size 4MB \
  -o /tmp/zio-esp32-app.bin "$ELF"

python "$IDF_PATH/components/partition_table/gen_esp32part.py" \
  "$IDF_PATH/components/partition_table/partitions_singleapp_large.csv" \
  /tmp/zio-esp32-partition-table.bin

# 启动器与实际构建的 ESP-IDF 产物；路径以本机 target 为准。
BOOTLOADER=$(find contribs/platforms/esp32/target -path '*esp-idf-sys*/out/build/bootloader/bootloader.bin' | head -1)

esptool.py --chip esp32c3 merge_bin \
  --flash_mode dio --flash_freq 80m --flash_size 4MB --fill-flash-size 4MB \
  -o /tmp/zio-esp32-flash.bin \
  0x0 "$BOOTLOADER" \
  0x8000 /tmp/zio-esp32-partition-table.bin \
  0x10000 /tmp/zio-esp32-app.bin
```

## 运行

```bash
qemu-system-riscv32 -M esp32c3 -nographic \
  -drive file=/tmp/zio-esp32-flash.bin,if=mtd,format=raw
```

串口出现上面的七行即通过。模块执行完后阻塞在 FreeRTOS delay，保持任务存活。

## 实板

有 ESP32-C3（4 MB flash）时可用：

```bash
espflash flash --flash-size 4mb \
  --partition-table "$IDF_PATH/components/partition_table/partitions_singleapp_large.csv" \
  contribs/platforms/esp32/target/riscv32imc-esp-espidf/release/zio-esp32
espflash monitor
```

`espflash` 会按 `partitions.csv` 写入分区表；本仓库尚无实板记录。

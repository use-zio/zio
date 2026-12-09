# Zio ESP32-C3 firmware

在 ESP32-C3 上启动 `zio-core`，用最小 AST 运行时求值固定程序
`(println (+ 1 2))`，串口应输出 `3` 与两个标记：

```
ZIO-ESP32 boot
3
ZIO-ESP32 result: nil
ZIO-ESP32 ok
```

## 边界

- 这是 **QEMU esp32c3 仿真**已实测的镜像，不是已支持硬件声明。没有实板
  flash/运行记录。
- 运行时是 ADR-076 决定 2 的最小 profile：`EvalContext` + 核心 builtins，
  **不加载 stdlib 与自举编译器**。板载 C3 约 200 KiB 通用堆，完整
  `language_context` 在启动时分配 192 KiB 的 reader/token 缓冲失败。
- 求值任务使用独立的 32 KiB 栈；ESP-IDF main task 默认栈放不下 AST 求值器。
- 镜像按 4 MB flash、ESP-IDF 内置 `partitions_singleapp_large.csv`
  （1500K factory）构建；`sdkconfig.defaults` 选择该表，仓库不维护自定义
  `partitions.csv`。

## 前置

- nightly Rust + `rust-src`
- `riscv32-esp-elf` 工具链、`ldproxy`
- ESP-IDF 5.x，`IDF_PATH` 指向其 checkout
- Espressif QEMU（`qemu-system-riscv32 -M esp32c3`）用于仿真

## 构建

```bash
export PATH="$RISCV32_ESP_ELF/bin:$HOME/.cargo/bin:$PATH"
. "$IDF_PATH/export.sh"
cd apps/esp32
CARGO_TARGET_DIR="$PWD/target" \
  cargo +nightly build --release -Zbuild-std=std,panic_abort
cd ../..
```

产物：`apps/esp32/target/riscv32imc-esp-espidf/release/zio-esp32`。

## 生成可启动镜像

`elf2image` 直接读取这次构建的 ELF；不要复用可能过期的
`libespidf.bin`（增量重链接不会自动重跑 esp-idf-sys 的打包步骤）。

```bash
ELF="apps/esp32/target/riscv32imc-esp-espidf/release/zio-esp32"
esptool.py --chip esp32c3 elf2image \
  --flash_mode dio --flash_freq 80m --flash_size 4MB \
  -o /tmp/zio-esp32-app.bin "$ELF"

python "$IDF_PATH/components/partition_table/gen_esp32part.py" \
  "$IDF_PATH/components/partition_table/partitions_singleapp_large.csv" \
  /tmp/zio-esp32-partition-table.bin

# 启动器与实际构建的 ESP-IDF 产物；路径以本机 target 为准。
BOOTLOADER=$(find apps/esp32/target -path '*esp-idf-sys*/out/build/bootloader/bootloader.bin' | head -1)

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

串口出现上面的四行即通过。程序求值后阻塞在 FreeRTOS delay，保持任务存活。

## 实板

有 ESP32-C3（4 MB flash）时可用：

```bash
espflash flash --flash-size 4mb \
  --partition-table "$IDF_PATH/components/partition_table/partitions_singleapp_large.csv" \
  apps/esp32/target/riscv32imc-esp-espidf/release/zio-esp32
espflash monitor
```

`espflash` 会按 `partitions.csv` 写入分区表；本仓库尚无实板记录。

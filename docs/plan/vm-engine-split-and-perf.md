# 第二阶段第一刀：`vm/engine.rs` 拆分蓝图与激进性能优化方案

> 关联任务：`TASK-24`（核心重构与模块迁出）× `TASK-23`（激进性能优化）
> 架构基准：`docs/design/core-boundary.org`（Frozen）与 `docs/design/binary-wire-v1.org`

---

## 一、`vm/engine.rs`（478 KB）零回归拆分蓝图

当前 `langs/core/src/vm/engine.rs` 单文件达 **478 KB（~10,049 行）**，不仅难以做热路径剖析，还已超出 GitHub 384 KB 代码索引上限。第一步先做**纯结构拆分（零语义变更）**，将单文件转为目录模块 `langs/core/src/vm/engine/`，保持 `crate::vm::engine::*` 对外 API 完全兼容：

| 目标子模块（`langs/core/src/vm/engine/`） | 行数上限 | 职责边界 |
| --- | --- | --- |
| `mod.rs` | ≤ 600 | `VmState`、`CallFrame`、`DynFrame`、`Outcome` 定义与公开入口（`run_artifact_on_engine`、`call_compiled`、`resume_continuation`） |
| `dispatch.rs` | ≤ 1,500 | 主字节码循环、`FUEL_BLOCK` 燃料计费与热点分支分派（冷路径标 `#[cold]`/`#[inline(never)]`，保持热点循环指令缓存紧凑） |
| `ops.rs` | ≤ 1,500 | 常量/局部/自由变量/全局槽存取、算术/比较/集合快路径操作码、多值寄存器（`mvalues`）操作 |
| `calls.rs` | ≤ 1,500 | 函数调用、尾调用（`TailCall`）、多分支 arity 分派、ZOS 泛化函数调用（衔接 `gf_dispatch_epoch`）与宿主回调边界 |
| `effects.rs` | ≤ 1,800 | `handle`/`handler`/`perform`/`resume`、多 shot 续体切片捕获与重入、无状态 prompt 快路径、续体屏障（ADR-065/079） |
| `extent.rs` | ≤ 1,200 | 统一 `DynFrame` 链（`Catch`/`RestartCase`/`Wind`/`Layer`）展开、`Extent` 清理生命周期与条件/异常传播 |
| `gc_roots.rs` | ≤ 800 | 操作数栈、调用帧链、续体快照与动态链的精确 GC 根集追踪 |

### 拆分验收门禁
1. 拆分提交**不混入语义或优化改动**，确保 diff 可审、可二分定位。
2. 定向回归全绿：`just check` + `conformance_three_face_contract` + `effect_contract` + `continuation_contract` + `extent_contract` + `vm_reentry_contract` + `dynamic_wind_contract`。
3. 拆分完成后立刻运行 `cargo bench -p zio-core --bench zio_bench`，将 `vm_execute_precompiled`、`effect_stateless_*`、`tail_loop_unit`、`production_run_source` 的基线数据记录到 `docs/plan/benchmarks.md`。

---

## 二、干净且激进的性能优化路线（按 ROI 排序）

在 `vm/engine/` 拆分完毕并钉死基准后，按以下 4 项推进，每项均以 `zio_bench.rs` 实测数据为准：

### 1. 紧凑 `Value` 布局（消除枚举膨胀 → 16B 门禁 / NaN-boxing 评估）
- **现状痛点**：`langs/core/src/value.rs` 中 `Value` 枚举若直接内嵌 `im::Vector`/`im::HashMap`/`BigInt`/`Rational`/`Complex`/`String` 等重变体，整个 `Value` 尺寸会被最大变体撑大到 32–48+ 字节，直接放大操作数栈 `push`/`pop`、`clone` 拷贝与 GC 扫描的缓存未命中。
- **Step 1（零 `unsafe`、立即可做）**：
  - 将所有大于 8 字节的重变体统一收拢为单指针（`Gc<T>` / `Arc<T>` / `Box<T>`），加上编译期断言 `const _: () = assert!(std::mem::size_of::<Value>() <= 16);`，立刻把操作数栈占用减半以上。
- **Step 2（激进目标：64-bit NaN-boxing）**：
  - 若 16B 下栈带宽仍是热点，评估将 `Value` 进一步压缩为 **8 字节 `u64` NaN-boxing**（`f64` 原位编码 + Quiet NaN 负载承载 `i48` 小整数、`Nil`/`Bool`/`Char` 与 48-bit 指针；`wasm32`/`riscv32` 的 32 位指针天然可直接装入低 32 位）。仅在零 UB、完整 Miri/GC 合同验证通过且基准提升显著（≥ 15%）时切换。

### 2. 扁平紧凑指令字 + 专用快路径操作码
- **现状痛点**：当前 `Vec<Instruction>` 中部分指令直接携带 `String` 等堆对象（如 `Instruction::Define(String)`），单个 `Instruction` 体积大且在热循环中存在指针追逐。
- **改造方案**：
  - 将运行时指令流压缩为紧凑定长指令字（`u32` 或 `u64`：`opcode: u8` + 定长寄存器/常量池/槽位索引），所有符号名与描述符统一沉入常量池索引，与 `ZBW1`（`docs/design/binary-wire-v1.org`）直接对齐；
  - 新增高频快路径指令：`AddInt`、`SubInt`、`LtInt`、`AddIntImm`、`GetLocal0..3`、`SetLocal0..3`、`CallDirect`、`TailCallSelf`，在整数快路径溢出时透明退回通用数值塔（保留完整 `BigInt`/`Rational` 精确语义）。

### 3. 单态内联缓存（Monomorphic Inline Cache）
- 为以下两类高频查找在字节码站点（或模块侧表）引入轻量 IC：
  - **全局槽位访问**：缓存 `(env_epoch, SlotRef)`，命中时 O(1) 直接读写，避免每步哈希表查找；
  - **ZOS 泛化函数分派**：直接复用现有 `(active_layer_id, gf_dispatch_epoch, class_id)` 失效键，单态命中时零分配直调目标方法闭包。

### 4. 零分配热路径 + `ZBW1` 二进制 Wire 落地
- **帧与效应热路径**：为无状态 `handle`（`bench_vm_effect_stateless`）和常规 `CallFrame` 引入栈切片/帧池复用，消除热循环里的 `Vec` 堆分配；
- **冷启动与自举提速**：按 `docs/design/binary-wire-v1.org` 推进 `ZBW1` 紧凑二进制格式，替代 923 KB `core.wire.json`，打掉 `+4.2 ms` 冷启动残余并大幅压缩 `test-self-host-raw` 耗时。

---

## 三、同步推进的核心瘦身与第一批迁出（并行解锁）

在 `vm/engine/` 拆完的同时，立即推进三项高收益减法，直接缩短后续每次迭代的编译与测试时间：

1. **隔离 Stage-0 AST（立减 204 KB 默认构建代码）**：为 `langs/core/Cargo.toml` 增加 `stage0-ref` feature，将 `interpreter.rs`（111 KB）与 `eval.rs`（93 KB）从默认 release / WASM / ESP32 构建中隔离（仅测试与参考面开启）。
2. **收敛 11 个零散 `[[test]]`**：除 `self_hosting`、`conformance_three_face_contract`、`wasm_barrier_contract`、`reduction_preempt_contract` 4 个特殊目标外，其余 11 个独立合同测试全部并入 `contracts` 单二进制。
3. **Batch 1 迁出**：
   - 剥离 `archive.rs` / `archive_tar.rs`（拔掉 `zip`/`tar`/`flate2`，在 `libs/zio/` 定义统一压缩 Effect/Protocol）；
   - 将 `image/*` 编排与清单校验迁入 Zio（顺手闭环 #74 `:features`/`:target` 与 provenance），Rust 仅留 `heap-snapshot`/`heap-restore` 原语。

---

## 四、Phase 2 落地进度与冻结基线（截至 Cut 21）

- [x] **`vm/engine.rs` 零回归目录拆分**：已拆分为 `dispatch.rs`、`ops.rs`、`calls.rs`、`effects.rs`、`extent.rs`、`gc_roots.rs`。
- [x] **16B 紧凑 `Instruction` + 超级指令融合 + 零分配热路径**：`tail_loop_unit` 7.36×–7.49×、`sum_loop_unit` 6.56×–6.65×、`effect_stateless_resume` 3.49×–3.52×、`effect_stateless_decline` 2.19×–2.32×（详见 `docs/plan/benchmarks.md`）。
- [x] **`ZBW1` / `ZB1B` 落地与拔掉 `serde_json` 强制依赖（TASK-23）**：`core.zbw1` / `hof.zbw1` 已成为默认内嵌装载通道；`serde_json` 收归可选 `json` feature，`zio-core --no-default-features` 降至 **44 crates（0 `serde_json`）**。
- [x] **剥离 `zioge` 编排层出 `zio-core`（TASK-24）**：`zioge` 编排与 `bindings` 已独立迁入 `langs/zioge`（`zio-zioge`），`zio-core` 仅保留最小只读 `runtime_zioge::open_zioge_graph` 接口。
- [x] **P2 首轮热点优化（Cut 25）**：`GlobalSlot` 单跳内联 `Cell` 缓存 + `SlotEvidence.native_kind`，`sum_loop_unit` 降至 **817.9 µs（-13.5%，7.59×）**、`plain_loop_baseline` **8.494 ms（-7.7%，7.13×）**、`effect_stateless_resume` 首次跌破 3 ms 至 **2.987 ms（-5.7%，3.73×）**、`tail_loop_unit` **7.915 ms（7.55×）**；同步落地 TASK-8 首个切片（`condition?` 62 → 61，Cut 26）。
- [ ] **后续 P2 编译器层优化**：`compiler.zio` 侧单值上下文消除冗余 `MvSeal`、编译期常量折叠与 `SelfTailCall` 发射（连同预编译产物同步刷新）；Continuation 惰性捕获与 `Value` 32 B → 24 B 留待 `TASK-8` 稳定后独立评估。

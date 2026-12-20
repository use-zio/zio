# Zio VM 性能基准追踪（Phase 2 / TASK-23）

> 基准工具：`cargo bench -p zio-core --bench zio_bench -- vm_execute_precompiled --sample-size 20 --warm-up-time 1 --measurement-time 2`
> 环境：Linux x86_64, `rustc 1.100.1` (`--profile bench` / release)
> 基线提交：`main` @ `52b15b3`

## `vm_execute_precompiled/*` 对比记录

| 基准项 | 基线 (`52b15b3`) | Cut 1 (`perf/vm-hot-path-dispatch`) | 变化 |
| --- | ---: | ---: | ---: |
| `sum_loop_unit` (10k `loop/recur`) | 6.209 ms | **4.709 ms** | **-24.2%** |
| `recursion_unit` (500 递归) | 539.9 µs | **434.2 µs** | **-19.6%** |
| `tail_loop_unit` (100k 尾调用) | 59.784 ms | **44.387 ms** | **-25.8%** |
| `plain_loop_baseline` (100k 块循环) | 60.537 ms | **44.410 ms** | **-26.6%** |
| `effect_stateless_decline` (1k 无状态 handle) | 4.984 ms | **4.806 ms** | **-3.6%** |
| `effect_stateless_resume` (1k handle+resume) | 11.143 ms | **9.934 ms** | **-10.9%** |
| `macro_unit` | 9.925 µs | **9.962 µs** | ~0% |

## Cut 1 改动摘要（零 `unsafe`，1,916 项测试全绿）

1. **`NativeKind` 注册期标签 + 数值整数内联快路径**（`value.rs`, `vm/engine.rs`）：
   - 用 1 字节 `NativeKind` 枚举替代每次原生调用上的 4 次字符串+元数据比对（`call`/`apply`/`perform`/`with-handler`）；
   - 为纯叶子原生函数（`numeric`/`predicates`/`strings`/`types`/`buffer`/`symbols`）跳过无观测意义的 `barrier::enter(HostCallback)`（消除每次调用的全局 `AtomicU64` + 2 次 TLS `RefCell` 借用）；
   - 在 `exec_call` 中对 `i64` 二元/一元 `+`、`-`、`*`、`1+`、`<`、`<=`、`>`、`>=`、`=` 做 `checked_*` 内联快路径，溢出或非整数时透明回退 `nf.call`。
2. **帧缓冲区对象池 + 同模块零克隆路径**（`vm/engine.rs`）：
   - `RunState` 新增 `locals_pool` / `stack_pool`（上限 64），消除常规编译函数 `Call`/`Return` 每次 2 次堆分配与释放；
   - `Outcome::Tail` 改为 `Option<Arc<ModuleArtifact>>`，同模块尾调用/返回跳过冗余 `Arc::clone`、`source.bind()` 与 `stamp_tail_origin`；
   - `bind_locals_iter` 按引用借用 `&closure.captures`，空闭包零克隆；`CallFrame` 压栈改用 `mem::replace` 消除冗余 `Gc<Env>` 克隆。
3. **无锁 `SourceMap::is_stdlib` 与 `SourceProvenance::bind` 单项缓存**（`span.rs`, `vm/types.rs`）：
   - `SourceMap` 增加 64 位无锁位图 `stdlib_mask`（`id < 64` 零互斥锁）；
   - `SourceProvenance` 增加单条 `Cell<(usize, usize)>` 缓存，跨模块调用（如调用 `core.zio` 的 `inc`）不再触发 `RefCell::borrow_mut` 与线性扫描。
4. **`GlobalSlot` 零 `Gc<Env>` 克隆命中 + `mvalues::clear` 布尔门禁**（`vm/engine.rs`, `env.rs`, `mvalues.rs`）：
   - `SlotEvidence::verify_and_read` 直接在借用链上读取槽值，命中时零 `Gc<Env>` 克隆；`SLOT_VALUE_BUCKETS` 改位掩码索引；
   - `mvalues` 增加 `HAS_PENDING: Cell<bool>` 快判，热路径单字节 TLS 读取跳过 `Option<Arc<...>>` 交换。
5. **实测避坑记录**：曾测试将 `BindingCell::Unbound` 装箱（`LocalSlot` 80B → 40B），但 `Instruction::Declare` 在 `effect_stateless_resume` 中高频执行，装箱引入堆分配导致该项退步 +14.7%，因此保留 `BindingCell` 内联，留待 `Value` 压缩至 16B（Cut 2）时一并自然减半。

## Cut 2：`Instruction` 紧凑布局（72 B → 16 B，`0002-perf-compact-instruction-16b.patch`）

- 将 `Instruction` 中 25 个冷变体（定义/元数据/文档/异常处理表等携带 `String`/`Vec` 的变体）统一装箱为 8 字节瘦指针 `Box<...>`，并增加编译期门禁 `const _: () = assert!(std::mem::size_of::<Instruction>() <= 16);`。
- 字节码内存体积直降 **78%**（72 B → 16 B，每条 64 B L1 缓存行可容纳 4 条指令，提升 4.5×）。
- 实测对比（累计 vs. `main` @ `52b15b3`）：
  - `sum_loop_unit`：6.209 ms → 4.709 ms → **4.650 ms（累计 -25.1%）**
  - `tail_loop_unit`：59.784 ms → 44.387 ms → **43.434 ms（累计 -27.3%）**
  - `effect_stateless_resume`：11.143 ms → 9.934 ms → **10.035 ms（累计 -10.0%）**
- 实测避坑记录：曾同时将 10 条热指令内联到 1,650 行的 `run_loop_inner` 中，反而因主循环寄存器压力增大导致 `sum_loop_unit` +4.3% / `effect_stateless_resume` +15.6%，已剥离保留纯 16B `Instruction` 布局（也进一步印证拆分 `vm/engine.rs` 与冷路径 `#[cold]` 隔离的必要性）。
- 验证：`cargo test -p zio-core --lib` 276/276 通过；核心 VM 合同（`effect`/`continuation`/`extent`/`vm_reentry`/`dynamic_wind`/`global_slot`）180/180 通过。

## Cut 4：`run_loop_inner` 冷路径与 unwind 循环剥离（`0004-perf-extract-run-loop-cold-paths.patch`）

- 将 `run_loop_inner`（原 1,678 行）中的 3 块真正冷路径（`install_resume_snapshot`、`capture_pause_error`、`capture_reduction_yield_error`）提取为 `#[cold] #[inline(never)]` 辅助函数，并将 ~980 行的 `Err` unwind / 续体切换分支提取为独立的 `handle_loop_error`（不加 `#[cold]`，因为 Zio 的 `Effect` 续体转移也走 `Err` 通道——实测加 `#[cold]` 会导致 `effect_stateless_*` 退步 +7%~11%，移除后反超）。
- 实测对比（累计 vs. `main` @ `52b15b3`）：
  - `tail_loop_unit`：59.784 ms → 43.434 ms → **42.531 ms（累计 -28.9%）**
  - `plain_loop_baseline`：60.537 ms → 44.410 ms → **43.606 ms（累计 -28.0%）**
  - `effect_stateless_decline`：4.984 ms → 4.806 ms → **4.21–4.47 ms（累计 -10.3% ~ -15.5%）**
  - `macro_unit`：9.925 µs → **9.707 µs（-2.2%）**
  - `sum_loop_unit`：6.209 ms → **4.655 ms（累计 -25.0%）**
- 验证：`cargo test -p zio-core --lib` 276/276 通过；核心 VM 契约 180/180 通过。

## Cut 6：热循环直接分发 + `LocalSlot::read` / 常量标量快路径 + 零冗余环境克隆（`0006-perf-hot-loop-direct-dispatch.patch`）

- 在 Cut 4/5 将 `run_loop_inner` 压缩至 ~240 行后，于 `dispatch.rs` 直接内联 8 条最高频标量/控制流指令（`Local`/`Capture`、`Const` 标量快路径、`Global`/`GlobalFn`/`GlobalCall`、`Jump`/`JumpFalse`/`JumpTrue`、`Bind`、`Pop`），消除 `run_loop_inner` → `exec_stack_ops` 双重分派开销。
- `LocalSlot::read` 拆分为 `#[inline(always)]` 绑定快路径 + `#[cold] #[inline(never)] read_slow`；`calls.rs` 将 `report_compiled_call`/`report_return` 前置 `observation.is_active() || teaching_active()` 门禁，并将 `callee_env` 改为所有权转移（消除每次编译函数调用/尾调用上的 1 次冗余 `Gc<Env>` 克隆与释放）。
- 实测对比（累计 vs. `main` @ `52b15b3`）：
  - `sum_loop_unit`：6.209 ms → 4.655 ms → **4.294 ms（累计 -30.8%）**
  - `tail_loop_unit`：59.784 ms → 42.531 ms → **40.489 ms（累计 -32.3%）**
  - `plain_loop_baseline`：60.537 ms → 43.606 ms → **40.587 ms（累计 -33.0%）**
  - `recursion_unit`：539.9 µs → 435.7 µs → **423.5 µs（累计 -21.6%）**
  - `effect_stateless_decline`：4.984 ms → **4.451 ms（累计 -10.7%）**
  - `macro_unit`：9.925 µs → **9.662 µs（累计 -2.6%）**
- 验证：`cargo test -p zio-core --lib` 276/276 通过；核心 VM 契约 180/180 通过。

## Cut 7：零依赖 `ZBW1` 二进制线协议 + `prelude_artifact` 进程级 `OnceLock` 缓存（`0007-feat-zbw1-binary-wire-and-prelude-cache.patch`）

- 新增 `langs/core/src/vm/wire_bin.rs`（严格对齐 `docs/design/binary-wire-v1.org`）：16 字节定长头（`b"ZBW1"` + 版本 + flags + ABI epoch + 段数）、升序 12 字节段目录（`STRING_POOL` / `CONST_POOL` / `PROTO_TABLE` / `BYTECODE` / `MODULE_META` / `SPAN_TABLE` / `DOC_TABLE`）、LEB128/ZigZag 确定性编码、`DecodeLimits` 分配前 fail-closed 防爆边界、以及 O(1) 段级 `strip_zbw1_docs`。
- `langs/core/src/prelude_artifact.rs` 新增 `OnceLock<Result<WireModule, String>>` 缓存，同一进程内重复构造 `EvalContext` 不再重复反序列化 901 KB JSON。
- `core.wire.json` 实测对比（`--release`）：
  - **体积**：923,012 B（901 KB JSON）→ **176,852 B（172.7 KB ZBW1，-80.8% / 5.2× 压缩）**
  - **解码耗时**：`serde_json::from_str` 5.976 ms → `ZBW1 decode_wire_bin` **1.500 ms（4.0× 提速，单次冷启动直省 ~4.5 ms）**
- 验证：`cargo test -p zio-core --lib` **279/279**（含 3 项 ZBW1 往返/确定性/段裁剪/畸形输入合同）+ `prelude` 及核心 VM 契约 **176/176** 全通过，零警告。

## Cut 8–18 累计成果（已合入 `main` @ `52bf0af` / PR #89）

在 Cut 1–7 基础上，Cut 8–18 依次完成了：
- `vm/engine/` 模块化拆分（`dispatch.rs`、`ops.rs`、`calls.rs`、`effects.rs`、`extent.rs`、`gc_roots.rs`）
- 零克隆编译函数调用/尾调用、懒帧模块/环境分配、`Gc` 热路径内联
- `Rc` 续体快照与 move-restore（消除 `effect perform/decline/resume` 深拷贝）
- 热标量循环扁平化、无锁 observer 标记、内联燃料/槽位检查
- 二元/一元 `i64` 超级指令融合、`MvSeal` 感知融合、比较-跳转融合、叶尾调用快路径
- 纯 Zio `libs/zio/json.zio` + 零依赖 `ZB1B` 二进制 bundle 容器 + `archive` feature 隔离（`zio-core --no-default-features` 正常依赖 66 → 48 crates）

## Phase 2 收口基线（Cut 19–21：`refactor/phase2-closeout`）

在 PR #89 基础上，完成 Phase 2（TASK-23、TASK-24）最后三项收口：
1. **Cut 19（内嵌 `ZBW1` 标准库产物）**：编译期通过 `langs/core/build.rs` 将 `assets/std/{core,hof}.zbw1.b64` 解包为 `$OUT_DIR/{core,hof}.zbw1`（`core`: 923 KB JSON → 176.9 KB ZBW1；`hof`: 33.5 KB JSON → 16.1 KB ZBW1），`prelude_artifact.rs` 与 `hof.rs` 改为 `OnceLock` + `ZBW1` 零 `serde_json` 装载。
2. **Cut 20（彻底移除 `zio-core` 对 `serde_json` 的强制依赖）**：引入零依赖 `WireValue` 替代 `WireFunction.captures` 与 `wire_bin` 中的 `serde_json::Value`；`vm/frontend::canonical_key` 改用零依赖 RFC 8259 字符串格式化；`io::ProcRequest::Spawn` 改为携带 `config_json: String`；`serde_json` 降级为可选 `json` feature。`zio-core --no-default-features` 彻底实现 **0 `serde_json` 依赖**，正常依赖树进一步降至 **44 crates**（较基线 66 crates 降 **33.3%**）。
3. **Cut 21（剥离 `zioge` 编排层出 `zio-core`）**：新建独立工具链 crate `langs/zioge`（`zio-zioge`）承接完整的 `zioge` 打包/解包/清单编排/legacy 转换与 `bindings`（迁出 1,730 行非核心编排代码）；`zio-lang` 与 `zio-host` 切换至 `zio-zioge`；`zio-core` 仅保留 ~160 行最小只读 `runtime_zioge::open_zioge_graph` 运行时装载接口。

### 冻结回归基线表（`vm_execute_precompiled/*`，release，`--sample-size 20 --warm-up-time 1 --measurement-time 2`）

| 基准项 | 原始基线 (`52b15b3`) | PR #89 (`05c63e7`) | Phase 2 收口 (`refactor/phase2-closeout`) | 累计加速比 |
| --- | ---: | ---: | ---: | ---: |
| `tail_loop_unit` (100k 尾调用) | 59.784 ms | 7.980 ms (7.49×) | **8.119 ms** | **7.36×** |
| `plain_loop_baseline` (100k 块循环) | 60.537 ms | 8.870 ms (6.83×) | **9.199 ms** | **6.58×** |
| `sum_loop_unit` (10k `loop/recur`) | 6.209 ms | 934.1 µs (6.65×) | **945.9 µs** | **6.56×** |
| `effect_stateless_resume` (1k handle+resume) | 11.143 ms | 3.193 ms (3.49×) | **3.167 ms** | **3.52×** |
| `recursion_unit` (500 递归) | 539.9 µs | 166.8 µs (3.24×) | **172.5 µs** | **3.13×** |
| `effect_stateless_decline` (1k 无状态 handle) | 4.984 ms | 2.271 ms (2.19×) | **2.150 ms** | **2.32×** |
| `macro_unit` | 9.925 µs | ~10 µs | **10.01 µs** | ~1.0× |

> 依赖树规模（`cargo tree -p zio-core --no-default-features -e normal`）：**66 crates → 48 crates（PR #89）→ 44 crates（Phase 2 收口，零 `serde_json` / 零 `zip` / 零 `tar` / 零 `flate2`）**。

## Phase 3 P2 优化基线（Cut 25–27：`refactor/phase2-closeout`）

- **Cut 25（`GlobalSlot` 单跳内联缓存 + `SlotEvidence.native_kind`）**：在 `GlobalSlot` 上以无锁 `Cell` 内联缓存单跳 `(env_id, env_gen, native_kind)`，并在 `SlotEvidence` 上直接缓存 `NativeKind`，彻底消除高频全局/原生调用路径上的 `RefCell::borrow()`、`SlotEvidence::path` 堆指针追逐与 `Env::slot_values` 借用。
- **Cut 26（TASK-8 首个收敛切片：62 → 61）**：将 `condition?` 由特殊形式收敛为普通内置谓词（`builtins/predicates.rs::is_condition`），同步清理 `special/mod.rs`、`builtins/query.rs::SPECIAL_FORMS`、`compiler.zio`、`evaluator.zio` 与 `DISPATCH_ARMS`，保留 `Instruction::ConditionQ` 线格式向后兼容。
- **实测排除的无效微调（已按红线回退）**：
  - 在 `dispatch.rs` `'fast: loop` 内扩展 `GlobalCall` 第三模式或新增大型窥孔分支（`PeepTailCallUnaryArg` / `PeepBind2Jump`）会导致主循环 L1 I-cache / 寄存器分配膨胀，抵消分派节省（`recursion_unit` / `sum_loop_unit` 出现 2–6% 回归）；
  - 将 `Continuation.frames` 逐帧包为 `Rc<CapturedFrame>` 在浅调用栈（1–2 帧）的 `effect_stateless_*` 场景引入额外 `Rc::new` 堆分配，净收益为负/持平。后续 `SelfTailCall` 与冗余 `MvSeal` 应直接在编译器层（`compiler.zio` + 产物重建）落地，而非膨胀运行时 `dispatch.rs`。

### 最新实测对比（`vm_execute_precompiled/*`，release，`--sample-size 20 --warm-up-time 1 --measurement-time 2`）

| 基准项 | 原始基线 (`52b15b3`) | Phase 2 收口 (`9d678a4`) | P2 (`a65e190` / Cut 25) | 较 Phase 2 变化 | 累计加速比 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `tail_loop_unit` (100k 尾调用) | 59.784 ms | 8.119 ms | **7.915 ms** | **-2.5%** | **7.55×** |
| `plain_loop_baseline` (100k 块循环) | 60.537 ms | 9.199 ms | **8.494 ms** | **-7.7%** | **7.13×** |
| `sum_loop_unit` (10k `loop/recur`) | 6.209 ms | 945.9 µs | **817.9 µs** | **-13.5%** | **7.59×** |
| `effect_stateless_resume` (1k handle+resume) | 11.143 ms | 3.167 ms | **2.987 ms** | **-5.7%** | **3.73×** |
| `recursion_unit` (500 递归) | 539.9 µs | 172.5 µs | **168.6 µs** | **-2.3%** | **3.20×** |
| `effect_stateless_decline` (1k 无状态 handle) | 4.984 ms | 2.150 ms | **2.182 ms** | ~持平 | **2.28×** |
| `macro_unit` | 9.925 µs | 10.01 µs | **9.89 µs** | **-1.2%** | ~1.0× |


## Phase 1 收官发布级双层基准报告（Cut 29–34：`feat/phase1-convergence`）

Cut 29–34 完成了特殊形式 61 → 19 一步到位收敛、`sort` 与高层字符串工具（`str-split`/`str-trim`/`str-replace`）纯 Zio 字节码迁移、以及 Cut 34 编译器治本优化（`compiler.zio` 单值已知上下文省略冗余 `MvSeal` + 轻量常量折叠，同时精简 `dispatch.rs` 中对 `Local`/`Constant` 不可能触发的死 `MvSeal` 分支，未膨胀 `'fast: loop`）。标准库预编译产物 `core.zbw1` 由 `194,064 B → 192,085 B`、`hof.zbw1` 由 `21,340 B → 20,948 B`；`zio-core --no-default-features` 保持 **0 警告**且运行时正常依赖树 **0 `serde_json`**。

### 1. 内部微基准（热执行，无冷启动：`vm_execute_precompiled/*`，release，`--sample-size 20 --warm-up-time 1 --measurement-time 2`）

| 基准项 | 原始基线 (`52b15b3`) | P2 基线 (Cut 25) | Cut 33 (优化前) | Cut 34 (优化后) | 较 Cut 33 变化 | 较原始基线加速比 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `tail_loop_unit` (100k 尾调用) | 59.784 ms | 7.915 ms | 7.804 ms | **8.053 ms** | +2.71% | **7.42×** |
| `plain_loop_baseline` (100k 块循环) | 60.537 ms | 8.494 ms | 8.643 ms | **8.386 ms** | **-4.27%** | **7.22×** |
| `sum_loop_unit` (10k `loop/recur`) | 6.209 ms | 817.9 µs | 805.99 µs | **778.49 µs** | **-3.52%** | **7.98×** |
| `effect_stateless_resume` (1k handle+resume) | 11.143 ms | 2.987 ms | 3.137 ms | **2.998 ms** | **-4.97%** | **3.72×** |
| `recursion_unit` (500 递归) | 539.9 µs | 168.6 µs | 157.88 µs | **160.80 µs** | +1.60% (噪声内) | **3.36×** |
| `effect_stateless_decline` (1k 无状态 handle) | 4.984 ms | 2.182 ms | 2.208 ms | **2.118 ms** | **-4.53%** | **2.35×** |
| `macro_unit` | 9.925 µs | 9.89 µs | 9.86 µs | **9.11 µs** | **-6.65%** | **1.09×** |

### 2. 主流语言跨语言对照组（冷进程端到端：`bash tools/bench.sh --output target/reports/phase1-cross-lang.jsonl`）

> 括号内为进程内纯执行时间（`self`）；Zio 源码执行口径为冷进程 `bootstrap (~309 ms) + compile (~220–370 ms) + execute (self)`，与预编译热执行（`vm_execute_precompiled`）的差距主要来自冷启动与源码编译。

| 负载 | Rust `-O` | Node (V8) | Python (CPython) | SBCL | Zio (源码冷进程 / `self`) |
| --- | ---: | ---: | ---: | :---: | ---: |
| `sum_10M` | 6 ms (`2.61 ms`) | 153 ms (`10.91 ms`) | 432 ms (`417.42 ms`) | `skipped` | 1,189 ms (`656 ms`) |
| `fn_call_10M` | 5 ms (`2.61 ms`) | 125 ms (`7.59 ms`) | 557 ms (`541.72 ms`) | `skipped` | 1,494 ms (`891 ms`) |
| `map_1000x1000` | 3 ms (`0.19 ms`) | 132 ms (`12.95 ms`) | 28 ms (`14.24 ms`) | `skipped` | 13,595 ms (`12,936 ms`) |
| `fib_30` | 6 ms (`3.27 ms`) | 130 ms (`8.20 ms`) | 84 ms (`71.77 ms`) | `skipped` | 1,126 ms (`441 ms`) |

### 3. Zio 七域基线（冷进程端到端：`bash tools/bench.sh --domains --output target/reports/phase1-domains.jsonl`）

| 域 | 用例 | 端到端耗时 | 进程内 `self` / 附加指标 | 状态 |
| --- | --- | ---: | --- | :---: |
| `startup` | `startup_minimal` | 309 ms | `result=0` | `completed` |
| `startup` | `startup_scalar` | 272 ms | `result=3` | `completed` |
| `startup` | `startup_module` | 425 ms | `result=42` | `completed` |
| `compile` | `compile_n200` | 16,234 ms | 200-fn 源码编译 | `completed` |
| `call` | `call_direct` | 752 ms | `self=154 ms` (300k 次调用) | `completed` |
| `dispatch` | `dispatch_single` | 2,670 ms | `self=1,866 ms` (200k 次单分派) | `completed` |
| `dispatch` | `dispatch_multi` | 2,818 ms | `self=1,918 ms` (200k 次多分派) | `completed` |
| `alloc` | `alloc_instances` | 1,389 ms | `5000` 实例 (`cells=6281`) | `completed` |
| `gc` | `gc_sweep` | 2,620 ms | `live_cells=5700, collections=1, pause_ms=44, steady_grown=0` | `completed` |
| `io` | `io_file` | 825 ms | `self=44 ms, bytes=65536` | `completed` |
| `io` | `io_stdout` | 662 ms | `self=45 ms, bytes=65536` | `completed` |


## Phase 2 首批性能重构（Cut 35：`feat/phase1-convergence`）

- **`hof.zio` 向量索引化遍历（`core--map-1` / `reduce`）**：在循环外区分 `vector?`，对 `Vector` 改走整数索引 `0..n` + `(get coll i)`，彻底消除每步 `(rest c)` 对 `im::Vector` 的切片分配拷贝。
- **ZOS 零分配直调快路径（`zos/gf.rs` + `zos/apply.rs`）**：在 `DispatchResult` 上缓存保守静态标志 `primary_uses_next`（检查主方法编译模块槽位是否引用 `*next-method*`）；无 `:around`/`:before`/`:after` 且 `!primary_uses_next` 时，即便存在更泛化的主方法，也直接调用 `primary[0]`，彻底绕过 `core--combine-methods`、`Env::new`、`terminal()` 闭包与 `apply` 参数展开。

### 实测对比（Cut 34 → Cut 35，release 冷进程端到端）

| 基准项 | Cut 34 (`self`) | Cut 35 (`self`) | 加速比 | 端到端变化 |
| --- | ---: | ---: | ---: | ---: |
| `map_1000x1000` | 12,936 ms | **2,125 ms** | **6.09×** | 13,595 ms → **2,705 ms** |
| `dispatch_single` (200k) | 1,866 ms | **248 ms** | **7.52×** | 2,670 ms → **1,117 ms** |
| `dispatch_multi` (200k) | 1,918 ms | **261 ms** | **7.35×** | 2,818 ms → **1,242 ms** |
| `call_direct` (300k) | 154 ms | **112 ms** | **1.38×** | 752 ms → **591 ms** |
| `sum_10M` | 656 ms | **607 ms** | **1.08×** | 1,189 ms → **1,065 ms** |
| `fn_call_10M` | 891 ms | **849 ms** | **1.05×** | 1,494 ms → **1,317 ms** |
| `fib_30` | 441 ms | **425 ms** | **1.04×** | 1,126 ms → **1,005 ms** |
| `gc_sweep` (`pause_ms`) | 44 ms | **33 ms** | **1.33×** | 2,620 ms → **2,254 ms** |

## Phase 2 尾调用快路径优化（Cut 39：`feat/phase1-batch-a-and-cleanup`）

- **`GlobalSlot` 同模块零捕获函数内联缓存（`vm/types.rs` + `vm/engine/slots.rs`）**：在单跳 `GlobalSlot` 上缓存 `(fast_fn_mod, fast_fn_index)`，3 次整数比较即可确认当前全局函数槽位仍绑定到同模块、同环境、零捕获的编译函数，动态重定义时自动由 `env.generation()` 失效。
- **零克隆一元自尾调用超级指令（`vm/engine/dispatch.rs`）**：在 `GlobalCall` 外置 `eval_self_tail_arg1` 辅助函数，融合 `GlobalCall(self) ; <i64 leaf/native arg> ; TailCall(1)` 为单步原地局部槽位更新，跳过 `Gc<Function>` 克隆/释放与操作数栈压弹，且不改动 ZBW1 线格式与 `'fast: loop` 主体结构。

### 实测对比（Cut 38 → Cut 39，`vm_execute_precompiled/*`，release，`--sample-size 20 --warm-up-time 1 --measurement-time 2`）

| 基准项 | Cut 38 基线 | Cut 39 | 变化 | 累计加速比（vs `52b15b3`） |
| --- | ---: | ---: | ---: | ---: |
| `tail_loop_unit` (100k 尾调用) | 8.158 ms | **6.404 ms** | **-21.55%** | **9.34×** |
| `plain_loop_baseline` (100k 块循环) | 8.259 ms | **6.290 ms** | **-23.69%** | **9.62×** |
| `sum_loop_unit` (10k `loop/recur`) | 781.58 µs | **765.79 µs** | **-2.91%** | **8.11×** |
| `recursion_unit` (500 递归) | 160.80 µs (Cut 34) | **146.32 µs** | **-9.01%** | **3.69×** |

---

## 跨语言同机基线与性能 Phase 1 落地（Cut 46 → Cut 48：`feat/perf-phase1`）

> 详见完整四阶段性能架构规划：[perf-architecture-roadmap.md](perf-architecture-roadmap.md)
> 环境：Intel Xeon 6985P-C (2 vCPU)，7.8 GiB RAM，Debian 12 x86_64；3 次中位数（Self ms，不含冷启动）。

### 1. Cut 46 跨语言对照组（含 SBCL `default` / `speed3` 与 LuaJIT 2.1）

| 引擎 | `sum_10M` (`self` / `wall`) | `fn_call_10M` (`self` / `wall`) | `map_1000x1000` (`self` / `wall`) | `fib_30` (`self` / `wall`) |
| --- | ---: | ---: | ---: | ---: |
| **Rust `-O` (`1.100.1`)** | 5.25 / 6.12 ms | 5.45 / 6.25 ms | 0.10 / 0.85 ms | 1.62 / 2.39 ms |
| **LuaJIT `2.1.0-beta3`** | 5.29 / 6.26 ms | 5.29 / 6.21 ms | 2.25 / 3.27 ms | 5.93 / 6.83 ms |
| **SBCL `2.2.9` (`speed3`)** | 3.00 / 14.87 ms | 17.00 / 28.30 ms | 11.00 / 23.54 ms | 5.00 / 15.50 ms |
| **Node `18.20.4` (V8)** | 10.20 / 138.94 ms | 7.80 / 128.19 ms | 10.61 / 125.98 ms | 7.76 / 106.28 ms |
| **SBCL `2.2.9` (`default`)** | 12.00 / 22.08 ms | 29.00 / 41.07 ms | 13.00 / 26.52 ms | 12.00 / 22.63 ms |
| **Python `3.11.2`** | 411.82 / 424.30 ms | 522.63 / 536.14 ms | 27.11 / 40.69 ms | 68.54 / 80.13 ms |
| **Zio Cut 46 (release)** | 632.00 / 1129.28 ms | 833.00 / 1395.76 ms | 1028.00 / 1699.84 ms (`mapv`) | 433.00 / 1047.70 ms |

### 2. Phase 1 优化落地（Cuts 47–49）

- **Cut 47**：修复 `tools/bench.sh` 中 SBCL 的 `SB-PROFILE` 包锁冲突（`report` → `bench-report`）与无效 `setf` 语法，并补齐 `(declaim (optimize (speed 3) (safety 0)))`。
- **Cut 48**：
  - 将 37 个纯叶子 `"collections"` 内置函数（`get`/`nth`/`first`/`rest`/`count`/`vector-conj`/`conj`/`cons` 等）归入 `NativeKind::Pure`，跳过热路径 `HostCallback` 屏障；
  - `calls.rs::dispatch_call_primitive`（`#[inline(never)]`）为 `(call f args...)` 增加零 `Vec` 分配快路径与 `eval_leaf_i64_call` 内联，并在 `exec_call` 增加 1/2 参定长无捕获快速绑定；
  - `core.zio` 的 `mapv`/`keep`/`juxt`/`take-while`/`drop-while` 循环改用 `(+ i 1)` 命中融合算术指令并重建 `core.{wire.json,zbw1.b64}`；
  - **实测效果**：`mapv_1000x1000` 绝对耗时由 `1028 ms → 775–835 ms`（且在同机 `sum_10M` 归一化比值下由 `1.63× → 1.11×–1.18×`，真实周期提速约 **1.4×–1.5×**）；`startup_scalar` 端到端由 `287 ms → 241 ms`（**-16%**）。
  - **实测避坑记录**：曾尝试在 `dispatch.rs` `'fast: loop` 的 `TailCall` 分支内联 `Outcome::Return` 帧弹出，因增大主循环 I-cache 占用导致 `sum_10M` / `fn_call_10M` 退步 ~9%，已按回归守卫立即回退。
- **Cut 49（规划归档）**：新增 [perf-architecture-roadmap.md](perf-architecture-roadmap.md)，系统规划后续 Phase 1 收尾（预编译 `compiler.zbw1.b64` 消除 ~200 ms Stage-0 启动与 16.2s 编译瓶颈）、Phase 2（`Value` 32B→16B→8B NaN-boxing + 扁平值栈 + Bump-Pointer Nursery GC + 堆快照冷启动）、Phase 3（Cranelift Tier-1 JIT + ADR-088 Safepoint Deopt）与 Phase 4（模块级类型推导 + `.zioge` AOT）。

## Phase 1–3 突破基线（Cut 50–51：零依赖 Tier-1 x86_64 JIT + `compiler.zbw1` 引导设施）

> 硬件/系统：Intel Xeon 6985P-C（2 vCPU），7.8 GiB RAM，Debian 12 Linux x86_64，3 次中位数实测（`--release`）。
> - **Cut 50（`b8b383d`）**：新增零外部依赖 Tier-1 x86_64 JIT（`langs/core/src/vm/jit.rs`，`--features jit`，`--no-default-features`/WASM32/ESP32-RISCV32 零代码体积），采用 W^X `mmap`/`mprotect` 内存纪律，覆盖纯 `i64` 全函数编译（自递归、自尾调用、叶函数内联）、OSR 回边循环 JIT（含 256 次预热阈值与基本块精确燃料计量 `drift == 0`）、以及 `map`/`mapv` 纯 `i64` 向量快路径；所有 `add`/`sub`/`imul` 均带 `jo deopt` 溢出守卫、`SlotGuard` 动态重定义守卫与 ADR-088/ADR-092 零回归隔离。
> - **Cut 51（`db059ae`）**：在 `build.rs`、`lib.rs`、`vm/frontend.rs`、`vm/loader.rs` 与 `vm/wire_bin.rs` 落地 `assets/compiler/compiler.zbw1.b64` 自动检测与零拷贝加载路径（`cfg(has_compiler_zbw1)`），保留 `bootstrap_compiler_stage0` 专供 `self_build` 三阶段自举不动点校验，并新增一键本地生成命令 `cargo test --release -p zio-core --lib rebuild_compiler_artifact -- --ignored --nocapture`。

### 同机跨语言实测对比（Self ms，3 次中位数）

| 基准项 | Zio Cut 46 | **Zio Cut 50–51 (JIT)** | 相对 Cut 46 | Python 3.11 | SBCL (默认) | SBCL (`speed3`) | Node 18 (V8) | LuaJIT 2.1 | Rust (`-O`) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `sum_10M` | 632.00 ms | **28.00 ms** | **22.6×** | 411.82 ms | 12.00 ms | 3.00 ms | 10.20 ms | 5.29 ms | 5.25 ms |
| `fn_call_10M` | 833.00 ms | **26.00 ms** | **32.0×** | 522.63 ms | 29.00 ms | 17.00 ms | 7.80 ms | 5.29 ms | 5.45 ms |
| `fib_30` | 433.00 ms | **9.00 ms** | **48.1×** | 68.54 ms | 12.00 ms | 5.00 ms | 7.76 ms | 5.93 ms | 1.62 ms |
| `mapv_1000x1000` | 1028.00 ms | **28.00 ms** | **36.7×** | 27.11 ms | 13.00 ms | 11.00 ms | 10.61 ms | 2.25 ms | 0.10 ms |
| `map_1000x1000` | ~1500 ms | **28.00 ms** | **~53×** | 27.11 ms | 13.00 ms | 11.00 ms | 10.61 ms | 2.25 ms | 0.10 ms |
| `startup_scalar` (Wall) | 287 ms | **259.7 ms** (待本地生成 `compiler.zbw1.b64` 后 < 50 ms) | -9.5% | — | — | — | — | — | — |

- 门禁验证：`cargo check -p zio-core --no-default-features` 0 警告；`cargo check -p zio-lang --no-default-features --features host-platform,py-bridge` 0 警告；`cargo test -p zio-core --lib` **290/290** 通过（含 5 项 JIT 专项测试与 `pause_capture_flushes_the_executed_tail_only`）；`effect_contract` **97/97**、`continuation_contract` **24/24**、`prelude_scope_contract` **20/20** 与 `the_freeze_boundary_charges_the_same_at_every_block_phase`（`drift == 0`）全通过。

## Tier-1.5 JIT 优化基线（Cut 53：寄存器分配 OSR 循环 + 窥孔融合 + 批处理 `map`/`filter`/`reduce`）

> 硬件/系统：Intel Xeon 6985P-C（2 vCPU），7.8 GiB RAM，Debian 12 Linux x86_64，3 次中位数实测（`--release`，单顶层 `(do ...)` 排除表单间编译耗时）。
> - **Cut 53（`493bcc2`）**：
>   - **OSR 循环寄存器分配（`r8..r11`）**：将前 4 个热点循环局部变量常驻调用者保存寄存器 `r8`/`r9`/`r10`/`r11`，并在 `first_mut_rel > last_call_rel` 静态安全条件下消除每轮 `[rbx]` 局部变量检查点写回（改为冷路径 `deopt_mid_label` / `deopt_backedge_label` 延迟回写），同时保留精确基本块燃料计量（`drift == 0`）；
>   - **寄存器直达窥孔优化**：在 `compile_loop`（`L1`–`L6`，含 2-var `recur` 零 `push`/`pop` 融合与内联叶函数融合）和 `compile_fn`（`P1`–`P3`，含 `Cmp+JumpFalse`、`Arith+SelfFn` 与 `Local/Const+Return` 融合）消除硬件栈 `push`/`pop`；同时修复嵌套闭包捕获槽偏移（`cap_count + arg_i`）与 `rebuild_compiler_artifact` 字段引用；
>   - **批处理切片 JIT 入口 + `reduce`/`filter` 快路径**：在 `CompiledJitFn` 中为 1 参/2 参纯 `i64` 函数生成 `batch_map_entry` 与 `batch_reduce_entry`（1024 元素栈分块、单次 FFI 进入执行全块），并在 `calls.rs`（绑定 `core.zio`/`hof.zio` 防用户遮蔽）接入 `map`/`mapv`、`filter`（`i64 -> bool`）与 `reduce`（原生 `+`/`-`/`*` 溢出检查折叠 + 2 参编译函数批处理折叠）。

### 同机跨语言实测对比（Self ms，3 次中位数）

| 基准项 | Zio Cut 46 | Zio Cut 50 (Tier-1) | **Zio Cut 53 (Tier-1.5)** | 相对 Cut 46 | Python 3.11 | SBCL (默认) | SBCL (`speed3`) | Node 18 (V8) | LuaJIT 2.1 | Rust (`-O`) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `sum_10M` | 632.00 ms | 28.00 ms | **10.00 ms** | **63.2×** | 411.82 ms | 12.00 ms | 3.00 ms | 10.20 ms | 5.29 ms | 5.25 ms |
| `fn_call_10M` | 833.00 ms | 26.00 ms | **10.00 ms** | **83.3×** | 522.63 ms | 29.00 ms | 17.00 ms | 7.80 ms | 5.29 ms | 5.45 ms |
| `fib_30` | 433.00 ms | 9.00 ms | **6.00 ms** | **72.2×** | 68.54 ms | 12.00 ms | 5.00 ms | 7.76 ms | 5.93 ms | 1.62 ms |
| `mapv_1000x1000` | 1028.00 ms | 28.00 ms | **27.00 ms** | **38.1×** | 27.11 ms | 13.00 ms | 11.00 ms | 10.61 ms | 2.25 ms | 0.10 ms |
| `map_1000x1000` (`count`) | ~1500 ms | 28.00 ms | **27.00 ms** | **~55.6×** | 27.11 ms | 13.00 ms | 11.00 ms | 10.61 ms | 2.25 ms | 0.10 ms |
| `reduce_native_1000x1000` (`+`) | — | — | **3.00 ms** | — | — | — | — | — | — | — |
| `reduce_fn_1000x1000` (`add2`) | — | — | **5.00 ms** | — | — | — | — | — | — | — |
| `filter_1000x1000` (`> 500`) | — | — | **16.00 ms** | — | — | — | — | — | — | — |
| `startup_scalar` (Wall) | 287 ms | 259.7 ms | **245.4 ms** (本地生成 `compiler.zbw1.b64` 后 < 50 ms) | -14.5% | — | — | — | — | — | — |

- 门禁验证：`cargo check -p zio-core --no-default-features` 0 警告；`cargo check -p zio-lang --no-default-features --features host-platform,py-bridge` 0 警告；`cargo test -p zio-core --lib` **291/291** 通过（含 6 项 JIT 专项测试与 `pause_capture_flushes_the_executed_tail_only`）；`effect_contract` **97/97**、`continuation_contract` **24/24**、`prelude_scope_contract` **20/20** 与 `the_freeze_boundary_charges_the_same_at_every_block_phase`（`drift == 0`）全通过。

## 块直写集合快路径 + 16B `Value` / 8B `Gc<T>` 瘦身基线（Cut 55–56）

> 硬件/系统：Intel Xeon 6985P-C（2 vCPU），7.8 GiB RAM，Debian 12 Linux x86_64，3 次中位数实测（`--release`，单顶层 `(do ...)` 排除表单间编译耗时）。
> - **Cut 55（`28b2b3c`）**：`try_run_map_vec_i64` 升级为 O(1) `coll.clone()` + `out.leaves_mut()` 直接原地改写 64 元素连续 `&mut [Value]` 叶子切片（消除逐元素 `push_back` 的 B-tree 节点分裂）；`try_run_filter_vec_i64` 与 `try_run_reduce_vec_i64` 升级为 `coll.leaves()` 直接遍历连续 `&[Value]` 叶子切片。
> - **Cut 56（`e8740f3`）**：将核心 `Value` 从 **32B 压缩至 16B**（编译期门禁 `const _: () = assert!(std::mem::size_of::<Value>() == 16)`），操作数栈、局部槽位与 `im::Vector` 64 元素叶子块内存带宽直接减半（`2048B → 1024B`）：
>   - 新增 `langs/core/src/intern.rs`：4B `Copy` 驻留符号 `Sym(NonZeroU32)`（`parking_lot::RwLock` 驻留表，`u32` 常数时间判等/哈希）、8B O(1) 克隆 `ZStr(Arc<String>)` 与 8B `Arc<ListPair>`（保持 `Debug` 输出字节一致）；
>   - `Value::Map` 装箱为 `Arc<im::HashMap<Value, Value>>`；
>   - `Gc<T>` 从 16B 压缩至 **8B**（`heap` 指针迁入 `CellHeader`，每活对象一次 `Rc` 强计数，同时减半 `Gc::clone`/`drop` 引用计数操作）。

### 同机跨语言实测对比（Self ms，3 次中位数）

| 基准项 | Zio Cut 46 | Zio Cut 53 (Tier-1.5) | Zio Cut 55 (`leaves`) | **Zio Cut 56 (16B `Value`)** | 相对 Cut 46 | Python 3.11 | SBCL (默认) | SBCL (`speed3`) | Node 18 (V8) | LuaJIT 2.1 | Rust (`-O`) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `sum_10M` | 632.00 ms | 10.00 ms | 10.00 ms | **7.00 ms** | **90.3×** | 411.82 ms | 12.00 ms | 3.00 ms | 10.20 ms | 5.29 ms | 5.25 ms |
| `fn_call_10M` | 833.00 ms | 10.00 ms | 10.00 ms | **8.00 ms** | **104.1×** | 522.63 ms | 29.00 ms | 17.00 ms | 7.80 ms | 5.29 ms | 5.45 ms |
| `fib_30` | 433.00 ms | 6.00 ms | 6.00 ms | **4.00 ms** | **108.3×** | 68.54 ms | 12.00 ms | 5.00 ms | 7.76 ms | 5.93 ms | 1.62 ms |
| `mapv_1000x1000` | 1028.00 ms | 27.00 ms | 13.00 ms | **11.00 ms** | **93.5×** | 27.11 ms | 13.00 ms | 11.00 ms | 10.61 ms | 2.25 ms | 0.10 ms |
| `map_1000x1000` (`count`) | ~1500 ms | 27.00 ms | 13.00 ms | **11.00 ms** | **~136×** | 27.11 ms | 13.00 ms | 11.00 ms | 10.61 ms | 2.25 ms | 0.10 ms |
| `reduce_native_1000x1000` (`+`) | — | 3.00 ms | 1.00 ms | **< 1.00 ms** | — | — | — | — | — | — | — |
| `reduce_fn_1000x1000` (`add2`) | — | 5.00 ms | 2.00 ms | **2.00 ms** | — | — | — | — | — | — | — |
| `filter_1000x1000` (`> 500`) | — | 16.00 ms | 10.00 ms | **8.00 ms** | — | — | — | — | — | — | — |
| `startup_scalar` (Wall) | 287 ms | 245.4 ms | 245.4 ms | **214.7 ms** (本地生成 `compiler.zbw1.b64` 后 < 50 ms) | -25.2% | — | — | — | — | — | — |

- 门禁验证：`cargo check -p zio-core --no-default-features` 0 警告；`cargo check -p zio-lang --no-default-features --features host-platform,py-bridge` 0 警告；编译期断言 `size_of::<Value>() == 16`、`size_of::<Sym>() == 4`、`size_of::<ZStr>() == 8`、`size_of::<Arc<ListPair>>() == 8` 全通过；`cargo test -p zio-core --lib` **291/291** 通过（含全部 9 项 `gc::tests::*` 与 6 项 JIT 专项测试）；`effect_contract` **97/97**、`continuation_contract` **24/24**、`prelude_scope_contract` **20/20** 与 `the_freeze_boundary_charges_the_same_at_every_block_phase`（`drift == 0`）全通过。

## Tier-1.5 SSE2 `f64` 浮点 JIT 基线（Cut 58）

> 硬件/系统：Intel Xeon 6985P-C（2 vCPU），7.8 GiB RAM，Debian 12 Linux x86_64，3 次中位数实测（`--release`，单顶层 `(do ...)` 排除表单间编译耗时）。
> - **Cut 58（`e1dabf1`）**：在零依赖 Tier-1.5 x86_64 JIT（`langs/core/src/vm/jit.rs`）与集合分派（`langs/core/src/vm/engine/calls.rs`、`langs/core/src/value.rs`）中落地完整 SSE2 `f64` 支持：
>   - **纯 `f64` 全函数 JIT + `fns_f64` 缓存槽**：支持 `Constant::FloatBits(u64)`、混合 `i64`/`f64` 自动拓宽（`cvtsi2sd`）、`addsd`/`subsd`/`mulsd`/`divsd` 与二元 `/`（`NativeKind::Div`）；纯 `(Int, Int)` 除法继续走解释器保持精确有理数语义；
>   - **混合 `i64`/`f64` OSR 循环 + `f64` 叶子函数内联**：`compile_loop` 按运行时局部槽位推断各变量为 `ValType::Int` 或 `ValType::Float`，`LeafOperand::FloatConst(u64)` 使循环内 `(add1f acc)` 直接 SSE2 内联（`fn_call_f64_10M` 由解释器 `1014 ms` 降至 **19.00 ms**，**53.4×**）；
>   - **精确 IEEE-754 `NaN` 与 `/ 0.0` 语义**：`ucomisd` 比较对 `NaN` 严格返回 `false`（含融合 `JumpFalse`）；二元 `f64 / ±0.0` 通过 `(bits << 1) == 0` 守卫退回解释器触发 `division-by-zero`（与 `numeric.rs:515` 及 `nonfinite_float_contract` 100% 一致）；
>   - **块直写 `f64` 集合快路径**：`map`/`mapv`、`filter` 与 `reduce`（含原生 `+`/`-`/`*`/`/` 与 2 参 `f64` 编译函数）全面复用 `leaves()`/`leaves_mut()` 64 元素连续叶子切片。

### Cut 58 实测数据（Self ms，3 次中位数）

| 基准项 | 类型 | Cut 56 (16B `Value`) | **Cut 58 (SSE2 `f64` JIT)** | 备注 |
| --- | :---: | ---: | ---: | --- |
| `sum_10M` | `i64` | 7.00 ms | **7.00 ms** | 零回归（`[8, 7, 7]`） |
| `fn_call_10M` | `i64` | 8.00 ms | **8.00 ms** | 零回归（`[8, 8, 8]`） |
| `fib_30` | `i64` | 4.00 ms | **5.00 ms** | 持平（`[5, 5, 5]`） |
| `mapv_1000x1000` | `i64` | 11.00 ms | **11.00 ms** | 零回归（`[12, 11, 11]`） |
| `reduce_native_1000x1000` | `i64` | < 1.00 ms | **1.00 ms** | 零回归（`[1, 2, 1]`） |
| `reduce_fn_1000x1000` | `i64` | 2.00 ms | **2.00 ms** | 零回归（`[2, 2, 2]`） |
| `filter_1000x1000` | `i64` | 8.00 ms | **8.00 ms** | 零回归（`[8, 9, 8]`） |
| `sum_f64_10M` | `f64` + `i64` | ~630 ms (解释器) | **18.00 ms** | 混合 OSR 循环（`[17, 18, 18]`） |
| `fn_call_f64_10M` | `f64` + `i64` | 1014.00 ms (解释器) | **19.00 ms** | 叶子内联 **53.4×**（`[19, 19, 19]`） |
| `harmonic_10M` (`(/ 1.0 i)`) | `f64` + `i64` | — | **58.00 ms** | 10M 次 `divsd` + `/0.0` 守卫（`[57, 58, 59]`） |
| `mapv_f64_1000x1000` | `f64` | — | **12.00 ms** | 追平 `i64 mapv`（`[12, 12, 13]`） |
| `filter_f64_1000x1000` | `f64` | — | **9.00 ms** | 追平 `i64 filter`（`[9, 9, 8]`） |
| `reduce_f64_native_1000x1000` | `f64` | — | **2.00 ms** | 叶子块直读（`[3, 2, 2]`） |
| `reduce_f64_fn_1000x1000` | `f64` | — | **2.00 ms** | 追平 `i64 reduce_fn`（`[2, 2, 3]`） |

- 门禁验证：`cargo check -p zio-core --no-default-features` 0 警告；`cargo check -p zio-lang --no-default-features --features host-platform,py-bridge` 0 警告；`cargo test -p zio-core --lib` **293/293** 通过（含 8 项 JIT 专项测试，新增 `jit_f64_fn_and_mixed_loop_and_div0_nan` 与 `jit_f64_mapv_filter_reduce`）；`contracts` **151/151**（`effect_contract`、`continuation_contract`、`prelude_scope_contract`、`nonfinite_float_contract`）与 `the_freeze_boundary_charges_the_same_at_every_block_phase`（`drift == 0`）全通过。

## ZOS 槽零拷贝与单态分派 + JIT 向量索引 `(get v i)` 基线（Cut 60–61）

> 硬件/系统：Intel Xeon 6985P-C（2 vCPU），7.8 GiB RAM，Debian 12 Linux x86_64，3 次中位数实测（`--release`，单顶层 `(do ...)` 排除表单间编译耗时）。
> - **Cut 60（`d3617fe`）**：
>   - 修复 `zos::class::ensure_migrated` 在判定 `target <= start` 之前无条件克隆整个 `instance.slots` `HashMap` 的热路径缺陷；
>   - `read_instance_slot` 新增未迁移直接实例槽零分配读取快路径（跳过 `precedence_revisions` `Vec<ClassRef>` 分配与 `SlotDefinition` 深克隆）；
>   - 新增 `NativeKind::SlotValue` 与 `try_fast_slot_value`，已最新实例直读跳过 `HostCallback` 屏障（需迁移时自动回落完整屏障路径）；
>   - `GenericFunction` 新增 GC 可追踪的 1-entry 单态分派缓存 `mono_cache`（3 次指针/纪元比较跳过哈希与 CPL 字符串比对），`calls.rs::dispatch_value` 补齐 `same_module`/`same_env`/`locals_pool` 复用与 `obs.is_active()` 门控。
> - **Cut 61（`9c3c46c`）**：
>   - Tier-1.5 JIT OSR 循环新增 `ValType::Vec`、`ExpectedSlot::VecValue` 守卫与 `zio_jit_vec_get_i64` 辅助调用，使循环内 `(get xs i)` 全程留在原生 x86_64 机器码并保持精确越界/非整数去优化；
>   - 新增 `L5f` 寄存器直达 `f64` OSR 窥孔与 `exec_call` 中 `NativeKind::Get`/`NativeKind::Count` 内联快路径。

### Cut 60–61 实测对比（Self ms，3 次中位数）

| 基准项 | 优化前基线 | **Cut 60–61 实测** | 提速比 | 备注 |
| --- | ---: | ---: | ---: | --- |
| `vec_get_1M` (`(get xs i)` × 1M) | 171.00 ms | **6.00 ms** | **28.5×** | JIT OSR 向量索引（`[7, 6, 6]`） |
| `zos_single_200k` (`mag` + 2× `slot-value`) | 296.00 ms (Cut 34: 1,866 ms) | **110.00 ms** | **2.69×** (累计 **17.0×**) | 零克隆 `slot-value` + 单态缓存（`[110, 109, 111]`） |
| `zos_multi_200k` (`collide` 2-arg GF) | 87.00 ms (Cut 34: 1,918 ms) | **63.00 ms** | **1.38×** (累计 **30.4×**) | 单态缓存 + `locals_pool`（`[64, 62, 63]`） |
| `sum_10M` / `fn_call_10M` / `mapv_1000x1000` | `7 / 8 / 11 ms` | **7 / 8 / 11 ms** | 零回归 | 全量 `i64`/`f64` 基准持平 |

- 门禁验证：`cargo check -p zio-core --no-default-features` 与 `cargo check -p zio-lang --no-default-features --features host-platform,py-bridge` 均 0 警告；`cargo test -p zio-core --lib` **294/294** 通过（含 9 项 JIT 专项测试，新增 `jit_vec_get_loop_and_oob_deopt`）；ZOS/Layer/Slot 契约 **127/127**、Effect/Continuation/Prelude/Nonfinite 契约 **151/151** 与 `the_freeze_boundary_charges_the_same_at_every_block_phase`（`drift == 0`）全通过。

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

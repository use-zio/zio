# Zio 彻底性能优化架构路线图（Phase 1 – Phase 4）

> 状态：Active（2026-12-19，已落地 Cut 47–56：零依赖 Tier-1.5 x86_64 JIT + 块直写 `leaves()`/`leaves_mut()` + 16B `Value` / 8B `Gc<T>` + `compiler.zbw1` 引导设施）
> 关联文档：`docs/plan/benchmarks.md`、`docs/plan/vm-engine-split-and-perf.md`、`docs/plan/roadmap.md`
> 架构红线：保留 Lisp-2、AMOP 风格 ZOS、多 shot 定界续体与效应内核（ADR-088）、零 `serde_json` 核心、WASM32/ESP32-RISCV32 跨端兼容，且不膨胀 `dispatch.rs` `'fast: loop`。

---

## 一、现状与物理差距诊断（Cut 46 同机基线）

在同机（Intel Xeon 6985P-C 2 vCPU，7.8 GiB RAM，Debian 12 x86_64）3 次中位数实测中，Zio Cut 46（纯字节码 VM，release）与主流语言引擎的纯执行耗时（Self ms，不含进程冷启动）对比如下：

| 基准项 | Zio (Cut 46) | Python 3.11 | SBCL (默认) | SBCL (`speed3`) | Node 18 (V8) | LuaJIT 2.1 | Rust (`-O`) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `sum_10M` | 632.0 ms | 411.8 ms | 12.0 ms | 3.0 ms | 10.2 ms | 5.3 ms | 5.3 ms |
| `fn_call_10M` | 833.0 ms | 522.6 ms | 29.0 ms | 17.0 ms | 7.8 ms | 5.3 ms | 5.5 ms |
| `map_1000x1000` | 1028.0 ms (`mapv`) | 27.1 ms | 13.0 ms | 11.0 ms | 10.6 ms | 2.3 ms | 0.1 ms |
| `fib_30` | 433.0 ms | 68.5 ms | 12.0 ms | 5.0 ms | 7.8 ms | 5.9 ms | 1.6 ms |

同时，Zio 7 域基线暴露了两个突出的前端/启动短板：
- `startup_scalar`：**287 ms**（而 `zio version` 仅 11 ms）
- `compile_n200`：**16,201 ms**（16.2 秒）

### 五大底层根因（定位到源码）

1. **编译器前端仍跑 Stage-0 AST 解释器（`langs/core/src/vm/loader.rs:580`）**
   - `core.zio` 与 `hof.zio` 已迁移至预编译 `ZBW1` 字节码（冷启动合计 ~7.5 ms），但 `bootstrap_compiler` 仍在每次启动时解析并 AST 解释执行 345 KB 的 `analyze.zio` + `declare.zio` + `compiler.zio`（吃掉 ~200+ ms 启动时间），并导致所有用户代码编译运行在 Stage-0 AST 解释器上（`compile_n200` 达 16.2 秒）。
2. **`Value` 体积为 32 字节且带引用计数写抖动（`langs/core/src/value.rs:700-794`）**
   - `Value` 枚举直接内嵌 `String`（24B）、`HashMap` 和双字段 `List`，使 `size_of::<Value>() == 32`（为 8B NaN-boxing 的 4 倍内存带宽）；且 `Value::clone()` 频繁触发 `Gc` / `Arc` 计数写操作。
3. **每对象独立 `malloc` + 40 字节 `CellHeader`（`langs/core/src/gc.rs:68-100`）**
   - `Gc<T>` 基于 `Box<GcCell<T>>` 与线程级 `HashMap` 注册表，每次堆分配都走系统分配器并插表，吞吐远低于 Bump-Pointer 年轻代。
4. **高阶函数与非尾递归路径的帧/屏障/分配开销（`langs/core/src/vm/engine/calls.rs`）**
   - `(call f args...)` 此前每次都 `drain().collect()` 分配堆 `Vec` 并 `remove(0)`；纯集合原语（`get`/`vector-conj`/`count` 等）未标 `NativeKind::Pure`，每次都进出 `HostCallback` 屏障；`mapv`/`keep` 循环调用 `(inc i)` 而未命中 `(+ i 1)` 融合指令。
5. **纯字节码解释器的物理天花板**
   - 解释器无论如何优化，在数值循环与递归上都只能做到领先 CPython 2×–5×（~70–180 ms）；SBCL/V8/LuaJIT 之所以在 3–15 ms 区间，是因为它们具备**类型推导/特化 + 拆箱 + 原生机器码生成（JIT/AOT）**。

---

## 二、四阶段演进路线与预期收益

| 阶段 | 核心改造 | `sum_10M` / `fib_30` 目标 | 启动 / 编译目标 | 相对主流位置 |
| --- | --- | --- | --- | --- |
| **Phase 1（本轮速赢）** | 零分配 `call` + 叶子回调内联 + 纯集合 `NativeKind::Pure` + `core.zio` 循环融合 + **预编译 `compiler.zbw1.b64`** | `mapv` 显著提速；零回归守卫 | `startup_scalar` 287 ms → < 50 ms；`compile_n200` 提速 5×–10× | 消除最刺眼的启动/编译与 HOF 分配短板 |
| **Phase 2（解释器极限 + 堆革命）** | `Value` 32B→16B→**8B NaN-boxing** + `u32` Symbol Interning + **扁平值栈** + 专用算术/跳转字节码 + **Bump-Pointer Nursery GC** + **堆快照冷启动** | 100–180 ms / 70–130 ms | 启动 < 20 ms；GC/分配提速 3×–5× | **全面反超 CPython 2×–4×** |
| **Phase 3（热路径 JIT）** | **Cranelift Tier-1 JIT**（`--features jit`）+ **ADR-088 Safepoint Deopt** 回退机制 | 15–35 ms / 15–30 ms | 热点编译延迟 < 5 ms | **逼近 SBCL 默认 / V8 级别** |
| **Phase 4（AOT + 类型特化）** | 模块级类型推导 + 可选类型声明 + 拆箱循环 + `.zioge` Cranelift/LLVM AOT | 4–12 ms / 4–10 ms | 生产包零 JIT 预热 | **追平 SBCL (`speed3`) 与 V8** |

---

## 三、分阶段详细工程设计

### Phase 1 + 提前落地的 Tier-1.5 JIT 与 16B `Value`（Cuts 47–57，已完成）

- **Cut 50（零依赖 Tier-1 x86_64 JIT，`langs/core/src/vm/jit.rs`）**：提前跨越纯字节码解释器天花板，在零外部 crate 依赖下以 W^X `mmap`/`mprotect` 实现全函数纯 `i64` JIT（自递归、自尾调用、叶函数内联）、OSR 回边循环 JIT（256 次预热 + 基本块精确燃料计量 `drift == 0`）与 `map`/`mapv` 纯 `i64` 向量快路径；实测 `sum_10M` 632→**28 ms（22.6×）**、`fn_call_10M` 833→**26 ms（32.0×，反超 SBCL 默认 29 ms）**、`fib_30` 433→**9 ms（48.1×，反超 SBCL 默认 12 ms 并逼近 V8 7.8 ms）**、`map`/`mapv_1000x1000` 1028→**28 ms（36.7×–53×）**。
- **Cut 51（`compiler.zbw1.b64` 零拷贝引导设施）**：`build.rs` 自动检测 `assets/compiler/compiler.zbw1.b64` 并启用 `cfg(has_compiler_zbw1)`；保留 `bootstrap_compiler_stage0` 专供 `self_build`；本地执行 `cargo test --release -p zio-core --lib rebuild_compiler_artifact -- --ignored --nocapture` 即可一键生成产物激活 ~30 ms 冷启动。
- **Cut 52（基准与路线图同步）**：将 Cut 47–51 同机跨语言实测数据与门禁结果同步至 `docs/plan/benchmarks.md` 与本路线图。
- **Cut 53（Tier-1.5 JIT：寄存器分配 OSR + 窥孔融合 + 批处理 `map`/`filter`/`reduce`）**：OSR 循环局部变量 `0..4` 常驻 `r8..r11` 并按静态安全条件消除每轮 `[rbx]` 写回，`compile_loop` / `compile_fn` 全面加入零栈 `push`/`pop` 窥孔融合，新增 `batch_map_entry` / `batch_reduce_entry` 与 `filter`/`reduce` 快路径；实测 `sum_10M` **10.0 ms（63.2×，追平 V8 10.2 ms、反超 SBCL 默认 12 ms）**、`fn_call_10M` **10.0 ms（83.3×，反超 SBCL `speed3` 17 ms）**、`fib_30` **6.0 ms（72.2×，反超 V8 7.76 ms、追平 LuaJIT 5.93 ms）**、`reduce_native_1000x1000` **3.0 ms**、`reduce_fn_1000x1000` **5.0 ms**、`filter_1000x1000` **16.0 ms**、`map`/`mapv_1000x1000` **27.0 ms**。
- **Cut 54（Tier-1.5 基准与路线图同步）**：更新同机跨语言对比表、门禁验证结果并输出 `dd06b35..HEAD`（Cuts 47–54）统一 `git format-patch` 交付包。
- **Cut 55（块直写 `im::Vector::leaves()` / `leaves_mut()`）**：`map`/`mapv` 改为 O(1) `coll.clone()` + `leaves_mut()` 直接原地改写 64 元素叶子块，`filter`/`reduce` 改为 `leaves()` 直接切片遍历；`map`/`mapv_1000x1000` 27→**13 ms**、`filter` 16→**10 ms**、`reduce_native` 3→**1 ms**、`reduce_fn` 5→**2 ms**。
- **Cut 56（`Value` 32B→16B + `Sym` 4B 驻留 + 8B `Gc<T>`）**：引入 `intern.rs`（`Sym`/`ZStr`/`ListPair`）、`Value::Map(Arc<HashMap>)` 与 8B `Gc<T>`，编译期锁定 `size_of::<Value>() == 16`；实测 `sum_10M` **7.0 ms（90.3×，领先 V8 31%）**、`fn_call_10M` **8.0 ms（104.1×，领先 SBCL `speed3` 2.1×）**、`fib_30` **4.0 ms（108.3×，领先 SBCL `speed3` 与 LuaJIT）**、`map`/`mapv_1000x1000` **11.0 ms（追平 SBCL `speed3` 与 V8）**、`reduce_native` **< 1 ms**、`filter` **8.0 ms**、`startup_scalar` 287→**214.7 ms（-25.2%）**。
- **Cut 57（基准与路线图同步）**：同步 Cut 55–56 实测数据并交付 `dd06b35..HEAD`（Cuts 47–57）完整统一补丁包。
- **Cut 58（Tier-1.5 SSE2 `f64` 浮点 JIT）**：为纯 `f64` 函数、混合 `i64`/`f64` OSR 循环、`f64` 叶子函数内联与 `leaves()`/`leaves_mut()` 集合快路径补齐 SSE2 机器码生成（严格保留 IEEE-754 `NaN` 比较、`f64 / ±0.0` 去优化报错与整数 `/` 有理数语义）；实测 `sum_f64_10M` **18.0 ms**、`fn_call_f64_10M` **19.0 ms（相对解释器 53.4×）**、`harmonic_10M` **58.0 ms**、`mapv_f64` **12.0 ms**、`filter_f64` **9.0 ms**、`reduce_f64` **2.0 ms**，且全部 7 项 `i64` 基准零回归。
- **Cut 59（基准与路线图同步）**：同步 Cut 58 SSE2 `f64` 实测数据并交付 `dd06b35..HEAD`（Cuts 47–59）完整统一补丁包。
- **Cut 60（ZOS 槽零拷贝 + 单态分派缓存 + `dispatch_value` 帧池化）**：修复 `ensure_migrated` 无条件克隆槽 `HashMap` 缺陷，落地未迁移实例槽零克隆快路径、`NativeKind::SlotValue` 零屏障快路径、`GenericFunction::mono_cache` 单态指针缓存与 `dispatch_value` 帧池化；实测 `zos_single_200k` 296→**110.0 ms（2.69×，相对 Cut 34 累计 17.0×）**、`zos_multi_200k` 87→**63.0 ms（1.38×，相对 Cut 34 累计 30.4×）**。
- **Cut 61（JIT OSR 向量索引 `(get v i)` + `f64` 寄存器窥孔 `L5f` + `get`/`count` 内联快路径）**：在 Tier-1.5 OSR 循环中支持只读向量引用（`ValType::Vec` + `ExpectedSlot::VecValue` 守卫）与精确越界去优化；实测 `vec_get_1M` 171→**6.0 ms（28.5×）**，全部 `i64`/`f64` 基准零回归。
- **Cut 62（基准与路线图同步）**：同步 Cut 60–61 实测数据并交付 `dd06b35..HEAD`（Cuts 47–62，共 16 提交）完整统一补丁包。

#### Phase 1 基础切片明细（Cuts 47–49）

- **Cut 47**：修复 `tools/bench.sh` 中 SBCL 的 `SB-PROFILE` 包锁冲突（`report` → `bench-report`）与无效 `setf` 语法，补齐 `(declaim (optimize (speed 3) (safety 0)))`。
- **Cut 48**：
  - 将纯叶子 `"collections"` 内置函数（`get`/`nth`/`first`/`rest`/`count`/`vector-conj`/`conj`/`cons` 等 37 个白名单函数）纳入 `NativeKind::Pure`，消除每次集合访问的 `HostCallback` 屏障；
  - 在 `dispatch_call_primitive` 为 `(call f args...)` 增加零 `Vec` 分配快路径，并复用 `eval_leaf_i64_call` 消除 `mapv`/`map`/`reduce` 中纯数值回调的 `CallFrame` 构造；
  - 在 `exec_call` 增加 1/2 参无捕获定长函数的直接绑定快路径；
  - 将 `core.zio` 中 `mapv`/`keep`/`juxt`/`take-while`/`drop-while` 的 `(recur (inc i) ...)` 改为 `(recur (+ i 1) ...)` 以命中融合算术指令；
  - 严格遵守 `'fast: loop` I-cache 守卫（实测发现 `TailCall` 内联返回膨胀 `'fast: loop` 导致 `sum_10M` 回退 9%，已立即回退）。
- **Cut 49**：预编译编译器前端为 `langs/core/assets/compiler/compiler.zbw1.b64`（沿用 `core.zbw1.b64` / `hof.zbw1.b64` 的 `build.rs` 零拷贝内嵌与 `OnceLock` 解码模式），`bootstrap_compiler` 直接装载编译态前端；保留 `bootstrap_compiler_stage0` 专供 `self_build` 三阶段自举不动点校验。
- **Cut 50**：同步基准报告与本路线图至 `docs/plan/`。

---

### Phase 2：解释器内功极限 + 内存与启动架构革命（建议 Cuts 51–58）

#### P2.1 紧凑 `Value`：32B → 16B（零 `unsafe`）→ 8B NaN-boxing
- **过渡步（16B，✅ 已在 Cut 56 落地）**：
  - 引入全局/上下文 `SymbolInterner`（`Symbol`/`Keyword`/`DsRef` 统一存 `u32` intern ID，彻底消除符号比较与拷贝的 `String` 开销）；
  - 将 `Value::String`、`Value::Map`、`Value::List` 收敛为 8B `Arc<...>` 句柄，加上编译期门禁 `assert!(size_of::<Value>() == 16)`，立减 50% 操作数栈与局部变量带宽。
- **终态（8B `u64` NaN-boxing）**：
  - `f64` 原位编码；Quiet NaN 的 48-bit payload 承载 `i48` 小整数（溢出无缝升级 `BigInt`）、`Nil`/`Bool`/`Char`/`Symbol(u32)` 与 48-bit 堆指针（WASM32 / ESP32-RISCV32 直接落低 32 位）。
  - 需通过 Miri + 全量 GC/续体契约验证，且基准提升 ≥ 15% 方可合入。

#### P2.2 扁平统一值栈（Flat Value Stack）+ 定长 `CallFrame`
- 将操作数栈与所有活动调用帧的局部变量合并至单一连续 `Vec<Value>`；`CallFrame` 压缩为 24–32B 定长元数据（`fn_index`, `pc`, `base_sp`, `dyn_base`），放入连续帧数组。
- **ADR-088 续体红利**：多 shot 定界续体捕获从“遍历并克隆多层 `Vec<LocalSlot>`”简化为连续内存段 `[prompt_sp..top_sp]` 的单次切片拷贝，既加速常规非尾递归（`fib_30`），也加速 `perform`/`resume`。

#### P2.3 专用算术/比较字节码 + `transient` 集合构建器
- 扩展 ZBW2/定长指令字，将 `AddI64`/`SubI64Imm`/`LtI64JumpFalse`/`VecGet`/`CallDirect` 编入紧凑定长操作码，减少 `GlobalCall` 槽位检查和模式匹配分支。
- 引入受控瞬态向量构建器（仅在未逃逸/单次线性构造路径使用，或在捕获续体时自动 freeze 退回持久化 `im::Vector`，确保多 shot 续体 100% 纯净），将 `mapv_1000x1000` 压至 `< 100 ms`。

#### P2.4 分代 Bump-Pointer Nursery GC
- 替换 `Box<GcCell<T>>` + RC 注册表：为每线程引入 2–4 MB 线性分配区（Bump-Pointer Nursery），新对象分配仅 3 条指令；Young GC 使用 Cheney Copying 扫描扁平值栈根集并复制存活对象至老年代（Immix / Mark-Sweep），消灭热路径上的引用计数写操作与每对象 `malloc`。

#### P2.5 预热堆镜像快照（Core Heap Snapshot）
- 构建期将 `core` + `hof` + `ZOS` + `compiler` 初始化完成后的堆与符号表导出为紧凑快照；启动时直接反序列化/重定位基址，将 `startup_scalar` 压入 `< 20 ms`。

---

### Phase 3：热路径 Tier-1 JIT（建议 Cuts 59–64）

- **架构选型**：基于纯 Rust 的 `cranelift-jit`（隔离在可选 Cargo feature `--features jit` 下，WASM/ESP32 构建零新增依赖）。
- **触发策略**：在 `FunctionRecord` 上挂轻量调用/回边计数器（如 1,000 次触发 Tier-1 编译），后台或同步将热函数编译为原生 x86_64/ARM64 机器码。
- **与 ADR-088 多 shot 续体 / 效应 / 数值塔的零妥协兼容**：
  - 仅对“静态无 `perform` / 无 `call-cc` 捕获”的纯热点函数生成激进机器码；
  - 在以下 4 个边界插入轻量守卫并触发 **Safepoint Deopt**（将寄存器状态物化回扁平值栈、切回对应字节码 `pc` 继续执行）：
    1. `i48`/`i64` 算术溢出（需升级 `BigInt`）；
    2. `GlobalSlot` 的 `env_gen` 发生变化（动态重定义）；
    3. 跨入未 JIT 的多态函数或触发 `perform`/`call-cc`；
    4. `FUEL_BLOCK` 燃料耗尽或调度器抢占。

---

### Phase 4：模块级类型推导 + `.zioge` AOT 原生编译（建议 Cuts 65+）

- 利用 Zio 封闭的 `module`/`export` 边界，在编译器中引入**局部类型推导**与**可选类型声明**（保持动态 Lisp 体验为默认，性能热点可标注）。
- 对模块内不逃逸的数值局部变量、定长数组和静态已知函数做拆箱（unboxed `i64`/`f64`）、过程间内联与循环级批量燃料检查。
- 复用 Phase 3 的 Cranelift IR（或可选 LLVM 后端），在 `zio build --target native` / `.zioge` 打包阶段直接 AOT 输出原生机器码，使计算密集型模块与标准库达到 SBCL `speed3` / V8 量级。

---

## 四、回归守卫与验收门禁

1. **热循环 I-cache 门禁**：任何优化提交均需跑 `zio_bench` 与 `tools/bench.sh`，禁止以牺牲 `sum_10M` / `tail_loop_unit` 换取单点微增；负收益改动立即回退。
2. **三面一致与语义门禁**：每阶段必须全绿通过 `cargo test -p zio-core --lib`、`conformance_three_face_contract`、`effect_contract`、`continuation_contract`、`extent_contract`、`zioge_contract` 与 `self_hosting`。
3. **跨端门禁**：`zio-core --no-default-features` 保持 0 警告、0 `serde_json`、`wasm32` / `espidf` 可编译。

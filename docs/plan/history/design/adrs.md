# Zio 架构决策记录（ADRs）

> 2026-10-07：以下 ADR 保留历史决策与证据；其中独立 Rust 库/旧目录目标由[当前架构](zio-architecture.md)及[批准目录计划](../plans/2026-10-07-language-first-layout.md)取代。库目标为 Zio；Groiz 是独立项目（[use-zio/groiz](https://github.com/use-zio/groiz)），不在本仓库。历史验收数字不代表本轮重新实跑。

> 轻量级架构决策日志。每个 ADR 记录一个关键决策的背景、决策、理由、代价、备选方案。
>
> ADR 的“已采纳”只表示设计决策成立，不表示其所有下游能力都已实现。
> 当前实现状态以[特性矩阵](../../feature-matrix.md)为准。

---

## ADR-001: Sexp 与 Value 分离

**状态**: ✅ 已实现（v0.1 → v0.2）

### 背景

Lisp 的同像性（homoiconicity）要求代码本身就是数据结构。宏接受代码（Sexp），变换代码（Sexp），返回代码（Sexp）。同时，eval 将代码求值为运行时的值。两个域需要的类型不同。

### 决策

```rust
// 代码域（语法树）
pub enum Sexp {
    Nil, Boolean(bool), Integer(i64), Float(f64),
    String(String), Symbol(String), Keyword(String),
    List(Vector<Sexp>), Vector(Vector<Sexp>), Map(HashMap<Sexp, Sexp>),
}

// 运行时域（值）
pub enum Value {
    Nil, Boolean(bool), Integer(i64), Float(f64),
    String(String), Symbol(String), Keyword(String),
    List(Vector<Value>), Vector(Vector<Value>), Map(HashMap<Value, Value>),
    Function(Arc<Function>), NativeFunction(NativeFn), Macro(Macro),
    // ZOS Phase 1:
    Object(Box<dyn ZosObject>),
}
```

Sexp 和 Value 之间通过 `From<Sexp> for Value` / `value_to_sexp` 转换。

### 理由

- 宏需要操作未求值的代码（符号需要保持为符号，而不是去环境查找）
- `quote` 需要将 Sexp 域直接映射到 Value 域
- Rust 的类型系统保证在两个域之间不会混淆

### 代价

- 两个类似的枚举
- 宏展开后需要 `value_to_sexp` 转换（O(n) 克隆）
- 偶尔需要手动 `into_value()` / `value_to_sexp()`

### 备选方案

- **单一类型**：一个枚举包含所有可能性。代价：`quote` 需要特殊的「暂停求值」标记，宏实现变得更复杂
- **使用 Rust trait 统一接口**：尝试用 trait 抽象。代价：向下转型的开销，失去 match 穷举检查

---

## ADR-002: EvalContext + EvalEngine trait

**状态**: ✅ 已实现（v0.2 重构）

### 背景

Zio 早期有 4 个 `thread_local!` 全局变量（MODULES、LOADING_STACK、REQUIRE_LOADER、隐式 GLOBAL_ENV）。这导致测试不可隔离、无法嵌入多个解释器实例、无法 mock。

### 决策

所有可变状态聚合到 `EvalContext` struct：

```rust
pub struct EvalContext {
    pub env: Arc<Env>,
    pub modules: RefCell<ModuleTable>,
    pub loader: RefCell<Option<Box<ModuleLoader>>>,
}
```

通过 `&dyn EvalEngine` trait 注入到特殊形式和 builtin 函数；当前
`EvalEngine` 组合已拆出的 `EvalRuntime` 与 `ModuleRegistry`。

### 理由

- 可测试性：mock engine 用于特殊形式测试
- 可嵌入性：多个独立 EvalContext 实例
- 安全性：0 thread_local 全局变量
- 打破循环依赖：trait 放在独立模块，不依赖 special/macros

### 代价

- 每个 NativeFn 签名多一个 `engine: &dyn EvalEngine` 参数
- `RefCell` 运行时借用检查（单线程下可忽略）
- `!Send` 约束——多线程时需要改为 Mutex

### 备选方案

- **Actor 模型**：将 EvalContext 封装在 actor 中，通过消息传递访问。代价：不适合同步 eval 调用
- **Generator/Coroutine**：用生成器管理状态。代价：Rust 生态不成熟

---

## ADR-003: Core 值的结构共享（im crate）

**状态**: ✅ 已实现

此 ADR 只覆盖 core 中 `im` 类型的结构共享。`libs/std/persistent.zio`
的 library API 状态（Experimental，部分函数待核心 map 迭代支持）以
[特性矩阵](../../feature-matrix.md)为准。

### 背景

Lisp 的默认数据结构应该是不可变的。函数式更新需要结构共享来避免 O(n) 克隆。

### 决策

使用 `im::Vector`（RRB 树）、`im::HashMap`（HAMT）作为 List、Vector、Map 的默认实现。

### 理由

- 结构共享使 cons/car/cdr 操作 O(log n)，对大多数集合可接受
- 不可变性防止 eval 中的意外副作用
- `im` crate 稳定、纯 Rust、无 unsafe

### 代价

- 比 `Vec` / `HashMap` 慢 2-5x（对小集合不明显）
- `im::HashMap` 的迭代顺序不确定
- `im::Vector` 索引访问 O(log n)，不是 O(1)

### 备选方案

- **Rust std Vec/HashMap**：可变、O(1) 索引。代价：失去不可变性保证
- **sled / btree**：更持久的存储。代价：不适合内存操作
- **自制持久化数据结构**：不必要——im crate 已充分成熟

---

## ADR-004: Span 嵌入 Sexp

**状态**: ✅ 已实现 — Sexp 各变体携带 `Option<Span>`，Reader 填充位置，
`SourceMap` 在 CLI 中注册多文件源；错误消息含行列号。

### 背景

Zio 当前只在顶层表达式中有源位置信息。错误消息形式：`"error: symbol not found: foo"` 没有文件/行/列。Reader 在 tokenize 时已有 Token 的位置信息，但未传播到 Sexp 树。

### 决策

将 `span: Option<Span>` 嵌入每个 Sexp 变体：

```rust
pub struct Span {
    pub start: BytePos,
    pub end: BytePos,
    pub line: usize,
    pub col: usize,
    pub source: SourceId,
}

pub enum Sexp {
    Nil { span: Option<Span> },
    Boolean(bool) { span: Option<Span> },
    // ... 每个变体携带 span
}
```

或者（代码更少的方式）将 Sexp 包装：

```rust
pub struct Spanned<T> {
    pub span: Option<Span>,
    pub inner: T,
}

pub type Sexp = Spanned<SexpKind>;

pub enum SexpKind {
    Nil,
    Boolean(bool),
    // ...
}
```

Reader 在 parse 时填充 Span。Error 显示时格式化。

### 理由

- 没有源位置的错误消息对用户不可用
- Reader 的 tokenizer 已经有位置信息——丢弃它是浪费信息
- 错误消息从 `"error: symbol not found: foo"` 变为带行号的可用消息

### 代价

- 每个 Sexp 节点 +16-32 bytes（取决于 Span 内联还是 Option 包装）
- Reader 需要传递位置信息（已有）
- 所有 eval 错误需要携带 Span（已有错误类型）

### 备选方案

- **SpannedSexp 包装类型**（当前方式）：特殊形式的错误处理需要额外的 `if let` 解包
- **单独的 SourceMap**：错误时从表查找。代价：查表开销

---

## ADR-005: EvalEngine 拆分为子 trait

**状态**: ✅ 已实现（当前 AST evaluator）

### 背景

早期 `EvalEngine` 把求值（`eval_expr`、`env`）和模块操作
（`register_module`、`find_module` 等）放在同一个 trait 中。对于不加载模块的
嵌入边界，这会暴露不需要的能力。

### 决策

当前实现拆分为两个能力 trait，并用 marker supertrait 组合完整 evaluator：

```rust
/// 最小编译/求值能力。不含模块和 ZOS。
pub trait EvalRuntime {
    fn eval_expr(&self, expr: &Sexp, env: &Arc<Env>, tail: bool)
        -> Result<TailResult, EvalError>;
    fn env(&self) -> &Arc<Env>;
}

/// 模块注册表。
pub trait ModuleRegistry {
    fn register_module(&self, m: Module);
    fn find_module(&self, name: &[String]) -> Option<Module>;
    fn is_module_loaded(&self, name: &[String]) -> bool;
    fn call_loader(&self, ...) -> Option<Result<Module, EvalError>>;
    fn begin_loading(&self, path: &Path) -> Result<(), EvalError>;
    fn end_loading(&self, path: &Path);
}

pub trait EvalEngine: EvalRuntime + ModuleRegistry {}
```

`EvalContext` 持有 `Arc<Env>`、`RefCell<ModuleTable>` 和可选 loader，分别实现
`EvalRuntime`、`ModuleRegistry` 与组合后的 `EvalEngine`。独立的
`ZosRuntime` 或 VM 能力 trait 尚不是当前 `context.rs` API；需要时另行决策。

### 理由

- 嵌入场景只需要 `EvalRuntime`，不需要模块和 ZOS
- 模块能力有独立的 `ModuleRegistry` 边界
- CLI/完整 AST evaluator 通过 `EvalEngine` 同时要求两种能力
- Future 可以添加 `IoHost`、ZOS 或 VM 能力 trait，而不污染核心求值接口

### 代价

- 需要求值与模块的调用点仍使用 `&dyn EvalEngine`
- 只实现 `EvalRuntime` 的嵌入器不能直接传给要求完整 `EvalEngine` 的 API

---

## ADR-006: Value::Object 作为 ZOS 入口

**状态**: ✅ 已实现 — `Value::Object(Box<dyn ZosObject>)` 已落地，
承载 ZOS Experimental 子集（Instance / GF 对象）；可调用性经
[ADR-013](#adr-013-zos-可调用协议zosapply)的 `zos::apply` 协议进入 eval。

### 背景

当前 `Value` 是 Rust 的封闭枚举。ZOS 需要支持 Heap Object（Instance、Class、GF、Method、Package），这些类型在编译期无法全部预知（MOP 扩展允许创建新的 Object 类型）。

### 决策

新增 `Value::Object(Box<dyn ZosObject>)` 变体：

```rust
pub trait ZosObject: std::fmt::Debug + Send + Sync {
    fn header(&self) -> &ObjectHeader;
    fn as_any(&self) -> &dyn std::any::Any;
}

pub struct ObjectHeader {
    pub class: ClassRef,
    pub flags: ObjectFlags,
    pub identity: Option<u64>,
}

pub enum Value {
    // 现有 Immediate 类型保持不变
    Nil, Boolean(bool), Integer(i64), Float(f64),
    String(String), Symbol(String), Keyword(String),
    List(Vector<Value>), Vector(Vector<Value>), Map(HashMap<Value, Value>),
    // 现有可调用类型（逐步迁移到 ZOS Object）
    Function(Arc<Function>), NativeFunction(NativeFn), Macro(Macro),
    // ZOS 入口
    Object(Box<dyn ZosObject>),
}
```

### 理由

- Immediate 类型保持内联（性能不损失）
- Heap Object 通过 trait object 获得开放扩展能力

- `as_any()` 允许向下转型到具体类型

### 代价

- `Object` 变体的堆分配和虚函数调用开销
- `apply()` 需要 `downcast_ref` 来区分 GF 和其他可调用对象
- Debug/Display 需要 vtable

### 备选方案

- **Value = 统一 GcHandle**：所有值通过 GC 指针访问。代价：Integer 也要装箱
- **Value = enum + 大量预定义变体**：每个新 Object 类型加一个变体。代价：MOP 无法扩展

---

## ADR-007: Condition System 分阶段实现

**状态**: 📋 待实现（ZOS Phase 1 简化版，Phase 2+ 完整版）

### 背景

Common Lisp 的 Condition System 依赖非局部控制流（`invoke-restart` 可以穿越多个栈帧）。在 Rust 的线性控制流（`Result` 传播）中完全实现这个模型需要复杂的基础设施（panic/unwind 或显式 continuation）。

### 决策

分两阶段实现：

**Phase 1**: 简化版，基于 Result 传播 + 局部 restart

```rust
pub enum TailResult {
    Value(Value),
    Recur(Arc<Env>),
    Restart(Symbol, Vec<Value>),  // 栈传播的 restart
}
```

支持 `(try body (catch Type handler))` 和 `(with-restart (name fn) body)`。Restart 不跨越函数调用栈——仅在同一个函数内或通过 `Result` 传播。

**Phase 2+**: 完整版，基于 handler_stack + 跨栈 invoke_restart

```rust
handler_stack: RefCell<Vec<HandlerEntry>>,

struct HandlerEntry {
    condition_type: TypeSpec,
    handler: Box<dyn Fn(&Condition, &dyn ZosRuntime) -> HandlerResult>,
    restarts: Vec<Restart>,
}
```

### 理由

- Phase 1 满足 80% 的需求（try/catch + 本地 restart），不需要复杂基础设施
- Phase 2 只在验证了确实需要完整 CL 风格条件系统后才实现
- 可以实际使用 Phase 1 来积累经验，指导 Phase 2 设计

### 代价

- Phase 1 的 restart 不穿透函数调用栈——某些 CL 习惯用法的移植不直接
- Phase 1 → Phase 2 可能有 API break（如果 Phase 1 设计不当）

---

## ADR-008: 4-参数 Dispatch Cache

**状态**: ✅ 已实现（与原设计的差异：缓存键是任意参数数量的类名哈希
`Vec<u64>`，而非固定 4 元组；`add_method` 时整体失效。类重定义的缓存
失效当前未处理——`defclass` 不支持重定义场景。）

### 背景

Generic Function 的多分派在 AST 解释器中已经是性能敏感路径。每次 GF 调用都需要参数类型收集、方法扫描、CPL 排序。对于常见情况（1-4 个参数），缓存可以大幅提升性能。

### 决策

使用前 4 个参数的类型 ID 元组作为哈希键：

```rust
pub struct DispatchCache {
    cache: HashMap<(u64, u64, u64, u64), MethodList>,
}
```

- 键：`(type_id_of_arg1, type_id_of_arg2, type_id_of_arg3, type_id_of_arg4)`
- 未命中时：完整扫描 → 按 CPL 排序 → 缓存
- 失效：`defmethod`、`defclass` 重定义时清除整个缓存

### 理由

- 4 参数覆盖了绝大多数 GF 调用（`draw rect` 1 参数, `collide car wall` 2 参数, `render mesh camera light` 3 参数）
- 哈希键是 4 个 u64——在栈上分配，堆无分配
- 缓存命中时 O(1)，不命中时 O(m·n) 但一次

### 代价

- 6+ 参数的分派缓存不命中（罕见情况）
- 缓存清除开销：`defmethod` 时全清除

### 备选方案

- **无缓存**：每次 GF 调用都完整扫描。代价：性能差 10-100x
- **单参数缓存**：只缓存第一个参数。代价：多分派场景不工作
- **Trie 缓存**：按参数类型逐层索引。代价：实现复杂度高

---

## ADR-009: 核心最小，其余是库

**状态**: ✅ 已采纳（v0.3 规范阶段）

### 背景

Zio 的路线图中规划了 Datalog 数据库、自学习模型框架、Agent 框架、
Clojure 风格集合等特性。如果全部进入 core，核心将膨胀到不可维护。

### 决策

明确划定核心与库的边界：

**Zio 核心包含**：
- Sexp/Value/Eval eval 循环
- ZOS（Class/GF/Method/MOP/Package/Condition）
- 最小编程原语（`+` `-` `cons` `car` `cdr` `map` `filter` `reduce` 等）

**Zio 核心不包含**（全部作为扩展库）：
- Datalog 查询（→ `zio-datalog`）
- Agent 编排（→ `zio-agent`）
- 自学习模型（→ `loom`）
- Clojure 风格集合（→ `zio-persistent`）
- Entity/Protocol（→ `zio-entity` / `zio-protocol`）
- Actor 并发（→ `zio-actor`）
- LLM API（→ `zio-llm`）

以上库名表达架构边界，不是交付声明；相关能力当前均为
[Planned](../../feature-matrix.md)。

### 理由

- 核心稳定性取决于它不做多少事
- 库可以独立迭代、版本、替换
- 用户按需加载——嵌入场景不需要 Agent 框架
- 社区可以通过库贡献新功能而不需要修改核心

### 代价

- 用户需要额外安装和加载库（包管理器成为必需的基础设施）
- 库之间的版本兼容性需要保证
- 某些库可能需要核心的 API 扩展（通过 MOP）


---

## ADR-010: 卫生宏分阶段实现

**状态**: ✅ 已实现（Phase 1：`syntax-rules` 模式匹配 + 自动重命名，见 `langs/core/src/macros.rs`；Explicit Renaming 等高级机制仍为规划）

### 背景

Zio 当前的 `defmacro` 是不卫生的——宏可以意外捕获调用者环境中的变量。卫生宏需要在宏展开时进行变量重命名，避免捕获冲突。

### 决策

分两阶段实现：

**Phase 2（当前）**：`syntax-rules` 模式匹配宏

```lisp
(defmacro swap! [a b]
  (syntax-rules ()
    ((swap! a b)
     (let [tmp a]
       (set! a b)
       (set! b tmp)))))
```

- 基于模式匹配（类似 Scheme R5RS）
- 卫生语义：只有模板**引入的绑定**（`let`/`loop` 绑定对、`fn` 参数、`def`/`defn` 名）及其引用被重命名；自由引用（内建函数、定义处辅助函数）原样保留，在调用方环境解析
- 支持 `...` 变参模式、零参宏与重复模式变量的相等约束
- 功能有限——无法在宏展开时执行任意计算

**Phase 3+**：Explicit Renaming / Syntactic Closures

```lisp
(defmacro my-macro [form]
  (call-with-implicit-renaming
    (fn [form rename compare?]
      ...)))
```

显式重命名，功能完整，可以实现最复杂的宏模式。

### 理由

- `syntax-rules` 的正确性容易验证（模式匹配 + 自动重命名）
- 覆盖 80% 的卫生宏需求（简单的 DSL、控制结构）
- Explicit Renaming 只在需要高级宏时才使用
- 从简单到复杂的渐进路线跟 Racket/Scheme 社区的经验吻合

### 代价

- Phase 2 的 `syntax-rules` 不支持宏内计算
- 从 `syntax-rules` 到 Explicit Renaming 的迁移可能需要宏库更新

---

## ADR-011: IoHost 抽象

**状态**: ✅ 已实现（含文件 I/O 收口）— IoHost 覆盖 stdout/stdin 与
`current_dir` / `read_file` / `write_file` / `file_exists`；
`slurp` / `spit` / `load` / `file-exists?` 全部经 IoHost 路由。
`StdIoHost` 使用真实文件系统；`BufferIoHost` 提供内存虚拟文件系统
（测试与沙盒）。`EvalContext` 持有唯一的 `SourceMap`，`load` 保留
span，加载文件内报错带真实行列号。WASM 侧 `WasmIoHost` 仍为后续项。

### 背景

Zio 当前的 builtin I/O（`println`、`read-line`）直接调用 Rust 的 `std::io`。这使测试无法捕获输出，WASM 嵌入需要重写 I/O，沙盒模式无法实现。

### 决策

新增 `IoHost` trait：

```rust
pub trait IoHost {
    fn read_file(&self, path: &str) -> Result<String, EvalError>;
    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError>;
    fn stdout(&self, msg: &str);
    fn stderr(&self, msg: &str);
    fn env_var(&self, name: &str) -> Option<String>;
    fn current_dir(&self) -> Result<String, EvalError>;
}
```

实现：
- `StdIoHost`（默认，打印到真实 stdout/stderr）
- `TestIoHost`（测试用，捕获到 Vec<String>）
- `WasmIoHost`（WASM 嵌入用，桥接到 JS 控制台）

### 理由

- 测试：捕获 stdout 用于断言
- WASM：替换 I/O 实现而不重写 builtin
- 沙盒：限制 `IoHost` 调用来实现安全模式

### 代价

- 每个 I/O 操作多一次虚函数调用
- Builtin 的 `&dyn EvalEngine` 需要扩展为包含 `IoHost`（通过 supertrait 或单独注入）

---

## ADR-012: 并发原语为同步占位，真并发延后决策

**状态**: ✅ 已采纳（诚实化决定）

### 背景

core 的 `Value` 含 `Future` 与 `Channel` 变体，`future-call` / `chan` /
`send!` / `recv!` 等 binding 已注册。但 `EvalContext` 因 `Env` 使用
`RefCell` 而是 `!Send`（ADR-002 已记录此约束），仓库中没有任何
`thread::spawn`：`future-call` 在当前线程同步求值后将结果包进 Future，
`deref` 的阻塞路径在实践中不可达。这构成 API 语义谎言——用户以为获得了
并发，实际为零；且与 README 的 agent 愿景（eval loop = agent loop，
需要真实异步 I/O）矛盾。

### 决策

1. 如实标注：并发原语的当前语义是**同步占位**（同步求值 + 值包装），
   在 [特性矩阵](../../feature-matrix.md) 与代码文档中显式声明。
2. `deref` 对未 `deliver` 的 promise 直接报错（同步运行时无人能唤醒
   阻塞等待，阻塞即死锁）；对 `future-call` 结果（已交付）行为不变。
3. **不再向 core 添加新的并发原语**；`Value::Future` / `Value::Channel`
   保留为数据形状（宿主嵌入方可用其驱动另一端）。
4. 真实并发的引入是独立决策，必须先回答 Env 的线程模型
   （Mutex 化 / 无共享 Actor / 绿色线程），形成新 ADR 后才动工；
   倾向将并发编排放在 `zio-actor` 库层而非 core。

### 理由

- 诚实优先：一个假装并发的 API 比"未实现"更糟。
- 同步占位已满足当前测试与演示需求；真并发是 VM/agent 阶段的前置决策，
  不是当下阻塞项。
- 在 AST 解释器上投资线程安全 Env 会在 VM 替换 Env 时被丢弃。

### 代价

- 短期内 `future-call` 无性能价值，仅保持 API 形状。
- agent 库的真实编排（LLM 调用、工具执行）被显式推迟。

---

## ADR-013: ZOS 可调用协议（zos::apply）

**状态**: ✅ 已实现

### 背景

`eval.rs` 的 `apply()` 直接 downcast 到 `GFObject` 并在 eval 层构建
method combination（`:before`/`:primary`/`:after`/`:around` 链）。这使
Runtime 层硬编码知晓 ZOS 的具体类型与分派语义，违反定理 5（协议比实现

重要）：MOP 的任何演化（分派缓存、combination 变体）都要修改 eval.rs。

### 决策

- `GFObject` 移入 `zos/gf.rs`（ZOS 层拥有自己的运行时对象形式）。
- 新增 `zos/apply.rs` 作为**唯一的** downcast 点：
  - `try_apply(obj, args, engine) -> Option<Result<TailResult, EvalError>>`
    —— eval 循环对不可调用对象返回 `None`，由 eval 自行报错；
  - `gf_shared(obj)` —— 反射 builtin 获取 GF cell 的受支持路径。
- method combination 构建逻辑整体迁入 `zos/apply.rs`；eval.rs 不再引用
  任何 ZOS 具体类型。

### 理由

- 分派语义回到 ZOS 层，MOP 演化不再触碰 eval 循环。
- 依赖方向单一化：`special/zos_forms → zos`（构造 GF）、`eval → zos::apply`
  （协议调用），无反向穿透。

### 代价

- GF 调用多一层间接（可忽略）。
- 未来若 MOP 需要更多 eval 钩子，应扩展 `zos::apply` 协议而非在 eval.rs
  加 downcast——这条边界由评审纪律与新 ADR 维护。

### 关联重构

- `builtins.rs` 单体（84 个绑定、1526 行）拆分为 `builtins/` 按域模块
  （numeric / predicates / collections / strings / zos_access / io /
  buffer / concurrency / json / macroexpand），`setup_env` 聚合注册；
  对外仅承诺 `setup_env`。拆分保持行为不变：`spit` 在拆分前即未注册，
  维持未注册并注释说明。

---

## ADR-014: 并发模型 —— 线程化与 VM 绑定，AST 解释器保持单线程

**状态**: ✅ 已采纳（技术验证完成，实现绑定 VM 阶段）

### 背景（已验证的事实）

ADR-012 将并发原语诚实化为同步占位，并把"真并发"推迟为独立决策。本 ADR
通过编译实验验证了当前类型系统的实际约束：

1. `Value` 同时 **!Send 与 !Sync**。第一个阻塞点是 `NativeFn.func:
   Arc<dyn Fn(...)>` 缺少 `Send + Sync` 约束。
2. 即使补上该约束，`Value::Function → Arc<Env>` 仍因 `Env` 的
   `RefCell<HashMap>` 保持 !Send（ADR-002 记录的约束）。
3. `Value::Object` 的 `Box<dyn ZosObject>` 同样阻塞——`ZosObject` trait
   未声明 `Send + Sync` 超trait（ADR-006 草案原本包含，落地时缺失）。

即：跨线程传递 `Value` 需要三处类型系统改动，缺一不可。

### 决策

1. **AST 解释器阶段不做线程化**。并发只在 VM（Phase 6+）落地，理由：
   VM 的调用帧是值栈 + 槽位，不共享 `Env` 链，天然规避 `Env` 线程
   安全问题；现在为 AST 解释器把 `Env` 改成 `Mutex` 是对注定被替换的
   结构做投资。
2. 并发形态采用**每线程独立 VM 实例 + Channel 消息传递**（CSP）：
   线程间只传 `Value`，不共享可变求值状态。`Value::Channel` 已是正确
   的桥接形状。
3. 在 VM 动工前，**允许**提前完成纯编译期的前置改动（无运行时成本）：
   - `NativeFn.func` 加 `Send + Sync` 约束（需确认现有闭包无违例）；
   - `ZosObject` 补 `Send + Sync` 超trait（与 ADR-006 草案对齐）；
   - `Env` 的内部可变性**留到 VM 一并解决**（唯一有运行时成本的项）。

### 否决的备选

- **Mutex 化 Env**：单线程解释器也要付锁成本，且 VM 阶段作废。
- **绿色线程 / async 运行时**：需要重写 eval 循环为状态机，成本最高；
  待真实 agent 负载证明需要后再评估。

### 代价

- agent 库的真实编排（LLM 调用、工具执行）继续等待——阻塞项被显式记录。
- "eval loop = agent loop" 的叙事在 VM 交付前对并发场景不成立，文档
  已如实标注。

---

## ADR-015: 内存模型 —— Arc 环泄漏已知，方案绑定 VM 阶段

**状态**: ✅ 已采纳（问题已复现并有测试锚定）

### 背景

闭包捕获 `Arc<Env>`，环境又持有 `Value`。自引用定义（如
`(def f (fn [] f))`）构成 `env → f → Function → env` 的引用环，Arc
引用计数无法回收。测试
`eval::tests::arc_cycle_in_self_referential_closure_is_leaked` 用弱引用
句柄复现并锚定了该行为：context 释放后环境仍然存活。

### 决策

1. 泄漏为**已知且被测试锚定**的现状；仓库内所有长期运行场景（REPL
   会话、嵌入宿主）应知晓：自引用闭包的内存不回收。
2. 修复方案与 VM 一并决策（同 ADR-014 的绑定）：候选为 arena/池 GC
   （VM 帧天然分区）或弱 env 引用（`Function` 持 `Weak<Env>` + 提升
   失败即闭包失效——需要定义失效语义）。在 VM 之前不投入。
3. 若未来修复落地，翻转锚定测试的断言作为验收。

### 代价

- 长会话中的环泄漏会累积；对嵌入式长时运行是真实风险，文档需如实
  提示（已在本 ADR 与特性矩阵记录）。

---

## ADR-016: 程序合成模块 —— 学习型提议、语言化记忆、eval 裁判

**状态**: ✅ 已采纳(规划见 [synthesis-plan](../synthesis-plan.md);L1-L3 已实现为 Experimental,见[特性矩阵](../../feature-matrix.md);L4 经验闭环为 Planned)

### 背景

同象性学习器 MVP(`libs/learning/learn.zio`,枚举 + eval 评分)验证了"数据 →
搜索 → 程序"的闭环,但枚举提议器受组合爆炸约束(深度 2 即需秒级,
深度 3 不可行)。程序合成的瓶颈在提议而非评分;学习机器(LLM、遗传
算子、RL 策略、神经网络)是提议能力的不同来源;zio 的 eval 是共享的
确定性裁判。

### 决策

1. **一个循环,N 种提议器(SICP 4.3 amb 的确定性工程化)**:提议器
   协议 `(proposer task history) → 候选文本列表` 可插拔——枚举(默认)、
   LLM、遗传算子、混合同协议;解析、闭世界白名单、规范化去重、评分、
   选择、预算(`:max-generations` / `:max-evals`)全部在循环内,
   对所有提议器一致生效。提议器只产文本,不解析、不评分、不执行。
2. **唯一裁判教义**:eval 是唯一 ground truth;任何学习型组件(损失
   预测器、先验模型)只能重排/剪枝候选以节省 eval 预算,不得替代
   eval 判定成功。embedding 只做可选的语义桥(自然语言任务),不做
   候选去重(候选去重用 AST 规范化 + 结构哈希)。
3. **宿主协议外部 attach**:trait `LlmHost` / `EmbedHost` / `ModelHost`
   进 crate `loom`(H00 已交付,`contribs/native/loom/` 整体迁移;承载 "LLM API / 自学习"
   的宿主能力面;crate 内不含学习算法)。`ModelHost::respond` 是唯一
   provider 端口,窄口 `LlmHost` 经同一个桥接实现它——不保留并行
   text-only transport。
   `loom::install(ctx, …)` 以 NativeFn 闭包注册 `llm-complete` /
   `embed`,core 零改动;无宿主返回 `capability-denied:` 前缀的稳定
   错误(合同锚定)。**不采用** IoHost 式 `EvalContext` 字段方案——
   trait 进 core 违反 ADR-009;协议独立成 crate 的前提是注入点外置。
4. **RL 环境视角**:循环天然是 RL 环境——state = (task, history)、
   action = 候选批、reward = −损失;经验库记录的 (任务, 程序, 得分)
   即轨迹数据。RL 学习器与 bandit 元调度只是该数据流的消费者,
   无需改循环。
5. **确定性回放合同**:核心循环对同样提议永远产出同样结果;随机性
   (GP 的 `:seed`、LLM temperature 的 Mock 冻结)隔离在提议边界;
   Mock record/replay 使学习过程精确复现,replay miss 即 fail-fast。
6. **记忆的语言化(经验即数据)**:`libs/learning/memory.zio` 三索引经验库
   ——结构索引(规范化 AST)、行为指纹(规范输入电池上的输出向量,
   解释器即 embedder)、可选向量索引(`libs/numa/vector.zio`,自然语言

   任务的语义桥);宏蒸馏升级为**反统一蒸馏**(Plotkin LGG →
   defmacro)+ **环境吸收**(宏定义进经验模块,后续学习 require 之,
   `:ops` 词汇表与白名单扩充;经验文件本身是可 load 的 zio 源码);
   学习指标含 DSL 收缩(求解程序描述长度随经验递减)。蒸馏候选须过
   既有合同测试。
7. **与 ADR-014 的关系**:阻塞式 LLM 调用如实标注为同步;真实 agent
   并发绑定 VM 阶段;WASM 侧(同步栈无法等待 fetch,Asyncify/worker
   未决)不在 L1-L4 承诺内,演示仅 Mock 回放。

### 理由

- 学习器的瓶颈在提议而非评分;提议抽象化后,枚举只是其中最笨的实现,
  新学习机器零改动接入,循环只有一份;
- 同像性使 LLM 等输出天然是可直接 eval 的数据——解析即校验是其他
  宿主语言需要额外基础设施才能获得的结构优势;
- 外部 attach 是"协议独立 crate + core 最小"唯一自洽的注入方式;
- RL 环境视角使泛化(ML/RL/NN)不产生新架构——只是同一数据流的
  新消费者与同一协议的新实现;
- 行为指纹使"解释器即 embedder"——数值/符号任务的记忆完全不依赖
  外部模型,向量只在对外的自然语言边界出现。

### 代价

- LLM 调用成本与延迟;缓解:全量记账、Mock 主导开发、候选缓存;
- 随机性引入可复现性风险;缓解:回放合同为强制合同测试;
- 新增一个 workspace crate;status 脚本 crate 计数需同步;
- `capability-denied` 以错误前缀约定而非类型化变体(避免 core 改动);
  如需真类型,另立 core 提案。

### 交付与衡量

分 L1-L4 四阶段,含论文(工作坊 → 完整)与汇报(内部里程碑 → 外部
分享)节点,详见 [synthesis-plan](../synthesis-plan.md) 第 3/5/6/7 节。

---

## ADR-017: Groiz 宿主边界与反馈政策 —— Zio 持策略，Rust 持合同

**状态**: 🟢 已实现 W00–W17（P1–P4 全部交付并实测）；P2–P4 的边界仍是本决策的约束

> 历史 W00–W17 组件与 demo 交付记录，不表示开放任务或新的 agent 产品主线完成。Groiz 的独立应用定位由 ADR-019 更新；本决策的制品、授权和反馈边界继续有效，实际依赖以 workspace manifest 为准。宿主 crate 与其工作包记录现属独立项目 Groiz，不在本仓库。

### 背景

ADR-016 把学习能力放在 Zio（策略/表示）与 `loom`（宿主协议）里，且
core 不引入任何领域字段。Groiz 要在此之上加入持久化、权限、预算与
真实张量训练，直接扩 ADR-016 会让它同时承担"库策略"和"产品宿主"
两种职责，违反它自己的"核心最小"代价条目。

### 决策

1. **新增可信宿主 crate（历史名 `grove`，现属独立项目 Groiz，不在本仓库）**，依赖方向单向：
   `core` ← `loom` ← `grove` ← `grove-app`。core 仍不认识
   学习概念；`grove::install` 以外部 attach 注册 native binding，未装配
   能力返回 `capability-denied:`（沿用 ADR-016 的前缀约定）。
2. **不可变内容先于引用提交**。制品按内容摘要寻址，写入顺序是
   临时文件 → fsync → 硬链接到摘要名 → 数据库事务提交清单。被杀进程
   只会留下无引用对象，不会产生指向不存在字节的已提交记录。
3. **反馈是纯 Zio 政策，宿主只做授权与事务**。字段作用域、人工优先于
   教师、冲突隔离（后写不获胜）、abstain 一等、冻结数据视图不变更，
   全部是 `libs/learning/learn/feedback.zio` 的纯函数；`grove` 不复制这套
   判断，只做角色门控、幂等回执和生命周期状态。
4. **教师是独立角色，不是 completion 的别名**。教师必须声明模态、
   输出类型、软输出词表和数据许可；未声明的能力按缺失报告，不以
   one-hot 伪造 logits。教师返回的程序是 `ProposedProgram`（提议），
   仍需过 reader 与白名单。
5. **记录 schema 版本并在不匹配时拒绝执行**，不静默迁移；错误分类
   固定为 invalid-input / capability-denied / conflict /
   incompatible-state / budget-exhausted / artifact-unavailable /
   timeout / cancelled / backend-failed。

### 理由

- 策略与合同分离后，P2 的双学习、检查点与群体调度都能复用 P1 的存储
  与政策，而不必把 SQL 或权限判断塞进 Zio；
- 内容寻址让"同一模型"成为可验证的身份，跨协议重评与模块组合才有
  稳定基线；
- 冲突隔离与 abstain 契约在第一片就落地，避免 P2 训练循环建在
  "最后写入者获胜"的地基上。

### 代价

- workspace 从 3 个 crate 增至 4 个，并引入 `rusqlite`（bundled
  SQLite）；status 脚本的 crate 计数改为从 manifest 推导；
- 策略逻辑分裂在 Zio 与 Rust 两侧，边界靠合同测试而非类型强制；
- 存储层当前只做提交与授权，不提供训练恢复；恢复能力属于 W06，
  在此之前 Checkpoint 的 `resume_level` 只是声明，不作恢复承诺。

### 交付与衡量

P1 证据：`cargo test -p grove`（store 22 + feedback 12）、
`cargo test -p loom --features http --test teacher_contract`（16），
以及本地教师真实训练并经 Rust 宿主查询。宿主侧制品与 W00–W17 全部记录
随宿主 crate 迁往独立项目 Groiz，不在本仓库；语言仓库保留的对应能力见
[特性矩阵](../../feature-matrix.md)。

---

## ADR-018: 组合、路由与部署 —— 语义身份，不是权重算术

**状态**: 🟢 已实现（W13、W16，并约束 W11 的推理路径）

> 以上为历史交付范围。2026-10-05 审核发现 frozen 声明尚未被 worker 优化器与联合参数提交强制执行；本文定义的冻结约束仍是目标不变量，不以组合校验或 demo 分数证明该保护已实现。

### 背景

W13 要求模块可组合，W16 要求多专家可集成。两者都面对同一个陷阱：
**等维不等于等义**。两个宽度相同的张量、一个形状相同的专家输出集合，
都可以被朴素实现直接拼接或平均，而结果在多数数据划分上看起来合理，
直到某一次划分把它拆穿。ADR-017 的"内容寻址即身份"只解决了"这是哪
份字节"，没有解决"这份字节说的是什么"。

第二个陷阱是引用与使用的混淆：ADR-017 的跨 actor 制品所有权检查保护
的是**引用**（一次运行不得建立在他人权重之上），而产品记录"用户看到
了模型的什么输出"是**使用**。若两者共用同一条检查，发布后的模型将无法
被任何产品记录预测——而预测正是纠正唯一能指向的对象。

### 决策

1. **模块声明语义空间，组合按空间校验而非按宽度**。`ModuleSpec` 携带
   `input_space` / `output_space`；`require_compatible` 在不等时返回
   `protocol-violation` 并点明"同宽不同义"。该校验集中在
   `validate_modules`，UI、张量图编译与 `compose` 三方共用同一函数，
   避免"某个调用方忘了看"。
2. **共享参数组是一个演化单元**，同组内冻结状态不得混用；组合的权限
   闭包取**最大值**——组合可以要求比其部件更多，绝不能更少。
3. **组合产生新身份与多父谱系**，父快照逐字节不变；局部替换亦是新快照。
   联合微调的计划强制 `evaluate_whole`，子模块的局部分数不能晋升整体。
4. **专家绑定进快照身份**：路由、各专家的确切快照版本、输出空间、组合
   规则与每调用预算共同构成 `EnsembleSpec`。异构输出空间在绑定时拒绝，
   运行期不做平均；无可用专家即 abstain，投票平局无胜者，`all-agree`
   缺一专家即 abstain（无法确立一致）。单次调用按**全部被调专家**计费。
5. **群体一致只是带一致度的蒸馏目标**，不是已验证标签；一致度与异议者
   一并返回，最终仍须走任务本身的验收。
6. **`put_prediction` 不要求所有权**（但要求快照已提交）。所有权规则继续
   保护引用路径；预测记录的是"已部署模型被谁使用过"，它必须对任何读者
   开放，否则产品无法记录纠正所指向的对象。

### 理由

- 语义空间的显式声明让"能拼"与"该拼"成为两条可分别测试的判断；
- 闭包取最大值使组合无法成为提权路径，而共享组约束避免了同一参数
  被恢复成两个冲突版本；
- 把路由与预算绑进身份，使"这次回答来自哪个模型组合、花了多少步"成为
  记录事实而非运行时约定；
- 区分引用与使用，使发布真正可用，同时不放松对训练路径的所有权保护。

### 代价


- `ModelSnapshot` 新增 `modules` / `ensemble` / `graph` 三个字段；旧
  记录以 `#[serde(default)]` 继续可读，但结构化快照的构造点显著增多；
- 语义空间目前是自由字符串，没有全局词表强制，因此校验依赖声明的
  一致性而非类型系统；
- 非分类器模块（只发射表征）没有准确率，报告为 `n/a` 并由合成体的任务
  评价裁决——这比给出一个无意义的 0.0 更难消费，但不会伪造分数。

### 交付与衡量

以下为独立项目 Groiz 的历史实测（宿主侧合同 composition 9、ensemble 12、
`grove-app` 的 `ui_contract` 5 与 `learning_e2e` 6、torch 侧 72，以及
`grove demo --case modular` 的真实演化与组合；均在宿主 crate 迁出本仓库前运行，
未在本仓库复现）：

`cargo test --workspace --all-features` 364 通过；
`demo --case modular` 真实演化并组合两个模块、拒绝异构空间、
联合训练至 1.000 并以整体分数发布。

---

## ADR-019: Groiz 独立应用与同像性逻辑演化

**状态**: ✅ 已采纳（2026-10-05）；新产品主线为 Planned，不代表运行时已实现

**执行入口**：该产品主线的实施计划与工作包随独立项目 Groiz 迁出本仓库。
T/C/I/H/G 是新的工作包，不重命名历史 L/W；实施前完成符号影响分析，
提交前检查变更范围。计划与文档同步不代表对应运行时能力已交付。

**命名与官方库边界补充（已采纳）**：Numa（4 字符）为计算库，Rill（4 字符）
为 CLI 库，Loom（4 字符）为 harness/ACP 库；Groiz（5 字符）为消费它们的应用。
三库独立版本、按需引入和安装，不是语言内置组成；Zio/ZOS 与自举工具链仍是
语言，核心不反向依赖库或产品。当前 `loom`/`zio-cli` 及历史命令不在文档
修订中重命名；H00/I00/C01 负责迁移/抽取/创建和全部调用者切换。
目标目录 `contribs/native/loom/`、`rill/`、`numa/` 与模块词根独立；实际注册表包 ID 尚未核验，
实施前锁定。此补充更新当前定位，不改写 ADR-009/016 等历史发生时的名称。

### 背景

此前将 Groiz 描述为“学习库 + 可选产品壳”，容易把产品价值等同于算法集合，
或把模型/教师/执行器全部实现当作应用交付前提。用户明确 Groiz 的第一身份
是独立应用：它组织模块、自学习过程与版本治理，公共能力按实际需要下沉。
首条主线是可编码 agent 逻辑、LLM 生成并执行 Zio 代码、站点审查与智能升级。

### 决策

1. **ZOS 保留在语言核心**。核心收敛是职责与语义入口收敛，不移除对象、
   类、泛型函数、方法或 MOP 方向；计算、CLI、学习和 agent 会话不进入
   领域特殊形式。ZOS 内部负责分派规则，执行器通过明确入口调用。
2. **工具链自举与应用演化分开验收**。目标为 Zio 编写完整展开、分析与
   编译器，Rust 保留最小运行时、宿主与必要性能原语。由初始执行器运行
   编译器，再编译自身并重复构建；对照程序行为与规范化产物。首轮语义
   集合明确包含所需 ZOS 能力，不以完整未实现 MOP 为启动前提。
3. **Groiz 是独立应用，不是通用学习库优先**。应用拥有模块组织、运行、
   反馈、实验、检查点、谱系、审查、发布与站点。内部可以有库结构；
   官方计算 Numa、CLI Rill、harness/供应商/ACP Loom 独立提供公开合同，
   应用消费这些库；受约束执行通过公开宿主接口接入。按实际需求实现接口，
   不预设微服务、插件平台或独立仓库，不重复语言/数值引擎，不让库依赖 Groiz。
4. **Zio 解释器模块同时支持代码工具与 agent 逻辑**。LLM 候选经解析、
   展开、能力检查与隔离执行，结果/错误/证据作为数据供修订；版本化 Zio
   程序真实驱动任务分解、上下文选择、路由、校验、修订与停止。复用现有
   执行器，不以展示 DSL、echo 或提示词摘要替代行为。
5. **同像性不自动等于解释性或正确性**。程序与依赖版本、实际执行路径、
   评价与变更证据相互关联。站点展示真实逻辑、调用、差异、回归与批准，
   敏感内容按许可保存或脱敏；LLM 自述不能替代事实记录，不承诺神经网络
   全部内部机制透明，也不要求未公开内部推理作为审计事实。
6. **自动实验，人工正式发布**。批准的预算、触发规则和可修改区域内可
   自动训练、提出候选与保存检查点；学习策略/教师配置/预算变更单独审批。
   ZOS、可信编译器、权限、独立评价、检查点验证和发布门槛不向普通任务
   开放。执行器与宿主提交同时验证冻结区；候选不能修改其自身评分规则。
   批准绑定候选与评价，发布仍检查硬门槛和预期旧版本；在途调用固定旧版，
   状态显式迁移或重置，失败不覆盖已发布版本。
7. **模块可追加，能力如实声明**。源码、向量、神经网络和 LLM 模块分别
   声明执行、更新、评价与检查点兼容能力。恢复区分权重初始化、学习续接
   和受控回放；未知兼容或缺少状态拒绝，不偷偷降级。反馈入库、纳入数据、
   训练消费、候选生成和正式发布是不同事实。
8. **ACP 先客户端后服务端**。Agent Client Protocol 为双向目标；
   Loom 客户端连接外部 agent，Groiz 教师适配器将回答/示范/程序提议转为
   有来源、许可的信号；之后由 Groiz（独立项目）装配 Loom 服务端，服务端入口
   归其自身仓库，不默认内置到语言 CLI。两方向分别验收，共享会话/权限，
   教师不持发布权限，ACP 不进入语言核心。

### 理由与代价

- 独立应用主线验证用户价值；官方库独立演进、按需消费，接口由真实复用驱动，不先建空框架。
- 可执行逻辑与事实记录支持审查及候选对照，比只调整提示词或展示训练分数更明确。
- 记录、隔离、状态兼容与独立评价是实际成本；同像性不会消除这些成本。
- 保留 ZOS 增加首轮自举语义范围，但不要求先完成全部未来对象系统功能。

### 备选方案

- 学习库优先、产品仅装配：不符合独立应用定位。
- 仅把 Zio 当生成代码工具：缺少真实 agent 内部逻辑的审查与演化。
- 同时完成所有模型后端或允许候选自动改写评价器：扩大交付面或破坏可信边界。

### 验收与当前差距

验收基线为新产品主线的 G1–G3：真实 Zio agent → 真实模型生成与执行 → 站点证据与候选差异 →
独立评价 → 人工批准升级。现有 CPU demo、检查点与存储合同继续复用。
Web train/resume 尚未接执行队列，冻结约束尚未贯穿优化器/提交，反馈消费证明、
持久进度及同像性逻辑审查待实现。历史 W00–W17 不为这些新能力提供完成证明。

## ADR-020: FFI 调用约定 —— 值即对象，链式即线程宏

**状态**: ✅ 已采纳（2026-10-10）；`->`/`->>` 已交付，JS 一等值已交付（wasm），Rust 宿主对象合同为方向性约定

### 背景

FFI 表面此前有两种不一致的形态：wasm 侧 `js/eval` 把 JS 结果 Debug 成字符串
返回，无法对返回对象做第二次操作；Rust 宿主（loom `install`、host bindings）
以平铺 native 函数暴露能力。ZOS 对象只有 `(gf obj args)` 调用约定，没有链式
语法。用户提出 FFI 的调用与实现方式需要充分考虑，并明确问及对象链式调用。

### 决策

1. **链式调用不进运行时**。不引入方法链 sugar、不改动 eval/apply。链式由
   bootstrap 线程宏 `->`（首参插入）与 `->>`（尾参插入）承担，适配一切值：
   ZOS 对象（`(-> obj (gf a) (gf b))`）、map、JS 句柄、普通函数。宏在
   `langs/core/assets/std/core.zio`，展开期构造，零运行时新语义。
2. **FFI 值是一等对象，不是字符串**。wasm 侧 JS 结果映射规则：null/undefined
   → nil，boolean/number/string → 对应原始值（整值浮点归 Integer），其余
   一律包装为不透明 `#<js-object>` ZOS 对象（原子分配 identity）。句柄可用
   `js/prop`（读）、`js/set`（写）、`js/call`（方法调用，参数按映射规则传入）
   操作，`js/eval` 返回映射后的真值而非 Debug 字符串。
3. **点分全局路径（wasm）**。`js/<global.path>` 符号在 env 查找失败时按
   JS globalThis 解析：`(js/console.log "x")`、`(js/Math.max 1 2)`、
   `(-> 3.7 (js/Math.floor))`。路径末端是函数则包装为捕获父对象为 `this`
   的 native 函数（`console.log` 真经由 `console` 调用）；是数据则按映射
   规则返回。已注册 builtin（`js/eval` 等）优先于该解析。解释器路径专用；
   字节码编译体不经过此钩子。接收者为原始值时按 `Object(x)` 语义装箱
   （`"abc"` 的 `length`/字符串方法可用）；Zio 复合数据（map/vector/list）
   经 JSON 规则深转换为纯 JS 数据传入，与句柄（不透明引用）明确区分，
   ZOS 对象仍在边界拒绝。
4. **Rust 宿主遵循同一合同**：宿主把 native 句柄包装为 `ZosObject` 实现
   （`header`/`as_any`/`clone_box`），操作以命名 native 函数暴露，返回宿主
   对象即可被 `->` 链式消费。不引入新的 Value 变体、不做每对象的调用协议
   （无 `__call__` 魔法方法），调用面始终是显式命名函数。点分解析是 `js`
   命名空间的 wasm 特例；Rust 宿主不获得隐式点分解析，仍以注册函数为准。
5. **边界拒绝静默损坏**。不支持把 ZOS 对象字符串化后传入 JS 或宿主；类型
   不符在边界报错并命名实际类型。复合数据的深转换是显式规则（经 JSON
   语义），不是静默降级——句柄与纯数据的区分因此保持。

### 后果与边界

- 链式表达力随宏与命名函数增长，不依赖运行时协议；代价是宿主不能给对象
  重载调用语法（Lisp 传统即 `(gf obj args)`，非缺陷）。
- `js/*` 仅存在于 wasm feature；native CLI 不暴露，`site_presets.rs` 契约
  只覆盖原生程序。JS 数组/函数到 Zio 复合值的深映射尚未实现（句柄保持
  不透明），需要时按本 ADR 增补映射规则并配契约。
- `->`/`->>` 是普通宏：展开结果中的裸符号会被求值，线程宏不引入引用语义。

---

## ADR-021: VM 唯一权威执行面

**状态**: ✅ 已采纳（2026-11-03 架构评审）；2026-11-04 **主体已实施**：默认装载逐 form compile→VM，契约收敛与 VM 模块拆分已落地；编译器环境隔离、增量编译性能仍待完善。源码入口见 [`vm/loader.rs`](../../../langs/core/src/vm/loader.rs)，阶段记录见 [roadmap](../roadmap.md)。此状态不表示下游 GC、call/cc 或 Package 已实现。

### 背景
以下背景描述采纳前的历史状态，不是当前默认执行路径。


当前语言语义存在三份权威实现：Rust AST 求值器（`eval.rs`）、Zio 元循环
（`interpreter.rs` + `assets/interpreter/`）、字节码 VM（`bytecode.rs`），
由三引擎一致性契约（`toolchain_contract.rs`，AST/VM/Meta 三面同跑）钉在一起。
每个语言特性需实现三遍。自举编译器（L02）已验收，但日常执行默认不走它：
REPL、脚本、`--app`、bounded runner、require 全部落在 AST 求值器
（`bytecode.rs` 的 `run_source` 实为 `eval_source_text` 转发，与自身文档
"Parse, compile, and run" 矛盾）；只有 `compile`/`image`/`self-build`
显式工件真正执行字节码。自举由此有退化为仪式的风险。

### 决策

1. **字节码 VM 是唯一语义权威执行面**。REPL、脚本运行、`require` 模块加载
   默认走 compile→VM；REPL 需要增量编译支持（按 form 编译进既有模块环境）。
2. **Rust AST 求值器降级为 stage-0 引导器**。只要求它能安装并运行 Zio 编译器
   源码（reader/expand/analyze/compiler），不再跟进新语言特性；它是脚手架，
   不是语义面。
3. **元循环定位为教学/观察工具与自举阶段部件**，退出三引擎一致性契约；
   teaching/observer 端口保持。
4. **契约测试收敛为两层**：① stage-0 AST 引导能装出编译器并产出与
   `self-build` 定点一致的工件；② VM 语义契约（吸收现 toolchain/runtime
   契约中对 VM 的断言）。
5. reader/expand/analyze/compiler 保持 datum→datum 纯函数管道形态，
   作为未来多语言模式（`#lang` 式 reader 组合）的扩展点。

### 理由

特性单点实现，成本降为 1/3；自举产物成为日常路径，自举持续被真实使用
（而非仅验收日实跑一次）；文档与实现的矛盾从根上消除；三份语义实现长期
漂移的风险（每加一个特性就要对齐三处）不再存在。

### 代价与备选

- 代价：REPL 增量编译是新增工程；`bytecode.rs`（4,500+ 行单文件）需拆分；
  AST 面冻结期间新特性在引导路径不可用。
- 备选：维持三引擎（接受三倍成本换取最大语义对照）；渐进收敛
  （双权威过渡期长，漂移窗口反而更大）。评审后选择一步到位。

## ADR-022: VM 拥有堆与可插拔 GC

**状态**: ✅ 已采纳（2026-11-03 架构评审）；**未实施**，与 ADR-021 同批迁移

### 背景

当前内存模型是 Arc/Rc 引用计数 + im 持久化结构。自引用闭包的环境环
无法回收，且该泄漏被测试固化为预期行为
（`arc_cycle_in_self_referential_closure_is_leaked`）。互递归闭包等环境环
在 Lisp 中是常态而非边角。引用计数无法演进为 tracing GC；"多种 GC 方式可
插拔"的目标要求运行时拥有堆。

### 决策

1. **Value 迁为句柄/索引表示**（u32 slot），堆由 VM 拥有；Rust 侧 API 以
   句柄操作值，根集由 VM 维护。
2. **GC 插拔点定义在堆层**：`Collector` trait；首个实现 mark-sweep，
   预留分代/增量实现的接口；分配路径与写屏障是 trait 的一部分。
3. im 持久化结构的取舍在迁移中重新评估：结构共享的收益与句柄堆的
   对象模型统一后决定去留，不预设。
4. 现有"泄漏即预期"测试改为 GC 正确性契约（环结构可回收）。
5. FFI/宿主边界（js 句柄、`ZosObject`、`host/*` 不透明值）以显式根注册
   约定接入，不依赖 Rc 计数保活。

### 理由

与 ADR-021 同向：反正收敛到 VM 为权威，Value 表示改造与执行面收敛一次
完成，避免"先补环收集器、再迁句柄堆"的两次重构。性能上限（分配局部性、
GC 与 VM 缓存友好）也只在句柄堆下可期。

### 代价与备选

- 代价：`value.rs` 与全部 builtins 重写，是本决策链中最大单项工程；
  image 序列化格式需适配句柄堆；wasm 边界全部过一遍。
- 备选：维持 Arc + 试探式环收集器（工程量小，但"多种 GC"实质放弃、
  性能上限封死）；暂缓（环泄漏继续累积，数值正确性修复不依赖此项，
  可先行）。评审后选择句柄堆路线，暂缓项中的正确性修复不阻塞在此。

## ADR-023: 完整 call/cc 进入语言核心

**状态**: ✅ 已采纳（2026-11-03 架构评审）；**未实施**，依赖 ADR-021/022

### 背景

当前语言无任何续体原语（无 call/cc、无 delimited continuations）；
控制转移仅有 condition/restart 与 unwind-protect 的逃逸语义。架构评审中
在"不进完整 call/cc（Clojure 路线）/ 完整 call/cc / delimited"三选项中，
用户明确选择完整 call/cc。

### 决策

1. 语言核心提供**完整 first-class `call/cc`**，语义对齐 Scheme（R7RS）：
   续体是一等值，可存储、可多次调用、可跨 dynamic-wind 重入。
2. 实现位置在 VM 层：调用帧显式堆分配后，续体 = 帧链快照（复制式语义）；
   这要求 ADR-021 的 VM 权威化与 ADR-022 的堆改造先行。
3. 与 condition/restart 的交互需要定义：restart 调用点跨续体重入时
   handler/restart 帧随快照恢复。
4. 与动态绑定（dynamic chain）的交互遵循 R7RS `dynamic-wind` 语义。
5. **预算语义**：续体重入重放执行段时重新计费 fuel——续体不得成为绕过
   执行预算的手段；wall-clock/cancel 语义在契约测试中钉死。

### 理由

Lisp 家族语义完整性；生成器、回溯、协程等控制结构的最强表达力基础；
用户明确拍板。

### 代价与备选

- 代价：VM 执行栈必须全堆分配（逃逸分析可后置优化，语义先行）；
  快照复制成本；fuel/取消模型需在续体语义下重新审计。
- 备选：escape-only（表达力不足，condition/restart 已覆盖该子集）；
  delimited continuations（工程更小、性能更好，但用户明确要完整语义；
  未来如需 delimited 可在其上加 prompt 层，反向不可行）。

---

## ADR-024: Package 模型做实 —— 一等 Package 与符号 intern

**状态**: ✅ 已采纳（2026-11-03 架构评审）；**未实施**，排在 ADR-021/022 之后

### 背景

当前 `do_defpackage` 是原型：构造 `Package` 后即丢弃，仅向 env 写
`*packages*` 等 keyword 指示（`zos_forms.rs` 自述 "can't easily store
Package as Value"）。与此同时 `module`/`require`/`export` 是另一套独立的
命名空间机制。两套概念并存且互不接通，是命名空间语义的最大混乱源。

### 决策

1. **Package 成为一等 Value 变体**：持有符号 intern 表与 use/export 关系，
   可作为值传递、比较、存储。
2. **defpackage 做实**：创建/修改 Package；`*package*` 动态绑定当前
   package；reader 按当前 package intern 符号（intern 接口暴露给 zio 层，
   与 ADR-021 的 datum 管道形态兼容）。
3. **module 保持文件级加载与打包单位**：`module`/`require`/`export` 负责
   加载、隔离与导出面；module 环境的符号解析落到 package。两者正交：
   package 管"符号叫什么"，module 管"代码从哪来、可见什么"。
4. 实现位置与 ADR-021/022 对齐：package 逻辑主要在 VM 侧；Value 变体
   随 ADR-022 的句柄堆迁移同步引入，避免两次改 Value。

### 理由

Common Lisp 传统中 package（reader 级符号 interning）与 module/package
系统（打包加载）正交互补；评审在"砍掉 defpackage 只留 module（Racket 式）"
与"做实"之间选择了做实，保留 Lisp 家族的符号语义深度。

### 代价与备选

- 代价：reader 与 package 耦合需要 intern 接口；迁移期 defpackage 语义
  变更——经核查 groiz 与 stdlib 均未使用 defpackage/`*packages*`，
  无现实破坏面。
- 备选：砍掉只留 module（更简，但放弃 CL 式符号管理）；评审后选择做实。

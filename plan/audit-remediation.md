# 审核整改工作包（AR 系列）

来源：[2026-11-08 语法与性能审核](history/2026-11-08-syntax-performance-audit.md)（下称"审核报告"）。AR 系列与 [work-packages](work-packages.md) 的 WP-08~14 路线**并行编号、互不占用**；实施纪律相同：先定细则（ADR）→ 失败合同 → 最小完整实现 → 全量回归 → 文档/矩阵更新 → 分片提交。本文是实施合同，不在文档中预造尚不存在的公开 API；每包产出含更新后的 `plan/feature-matrix.md` 受影响条目与执行记录（见文末）。

## 批次划分

- **批次 1（正确性，AR-01）**：三处缺陷并行修复（三个子代理，文件互斥）。**P2 基准锚点必须先于任何性能工作落地**，否则 AR-06~09 的前后对照没有可信基线。
- **批次 2（语言面补齐，AR-02~05）**：stdlib 两切片（同一代理串行，共享 core.zio）‖ 词法扩展（独立代理）‖ 语义陷阱文档（独立代理）。
- **批次 3（执行面，AR-06→09）**：串行执行，每步 Criterion 前后对照 + `tools/bench.sh` 冷窗口复测 + 全部合同绿后才进入下一步。

**批次验收门槛（每批通用）**：`cargo test -p zio-core` 全绿（含新增合同）；`cargo run -p zio-cli -- self-build --verify` 通过（凡触及 assets/ 或编译器）；性能批另有 Criterion 对照。提交粒度：每个缺陷/切片一个 commit，中文 conventional 风格；**不推送**（推送待用户指令）。

## AR-01：审核缺陷修复（P1 字符编译、P2 基准反置、P3 dispatch 一致性）

- **输入设计**：审核报告 §2.2 缺陷清单、§6.1/6.2 建议；[ADR-033](../docs/adrs.md)（字符/字符串显式转换，`str` 对字符保持可读形式）、[ADR-034](../docs/adrs.md)（`#` 起始 token 仅接受已知 dispatch）。
- **目标文件**：`langs/core/benches/zio_bench.rs`（P2）；`langs/core/src/builtins/strings.rs`、`assets/compiler/compiler.zio`、新增 `tests/compiled_literal_contract.rs`（P1）；`langs/core/src/reader/{lexer,reader}.rs`、`assets/interpreter/reader.zio`、新增 `tests/reader_dispatch_contract.rs`、`book/syntax-reference.md` 词法节（P3）。
- **真实前置**：ADR-033/034 已采纳（本包开工前已入库）。
- **行为验收命令**：`cargo test -p zio-core --test compiled_literal_contract`；`cargo test -p zio-core --test reader_dispatch_contract`；`cargo test -p zio-core`；`cargo bench -p zio-core --bench zio_bench -- --test`；`cargo run -p zio-cli -- self-build --verify`。P1 合同覆盖 ASCII/命名字符与容器内字符保值（多字节字面量若 reader 不支持则记录该边界）；P3 覆盖 `a#b` 仍合法、`#"str"` 既有拒绝不回归；P2 修后 `sum_loop_unit` 输出 49995000 且耗时随循环量缩放。
- **产出／不做**：三处缺陷闭合、基准锚点可信；不借机改 `str` 全局语义（ADR-033 已裁决）、不实现块注释/`#_`（AR-04）、不动 VM、点对文本歧义仅文档化（见 AR-05）。

## AR-02：stdlib 高优先切片

- **输入设计**：审核报告 §2.4 高优先缺口；[ADR-035](../docs/adrs.md)（高优先 API 面，名称与语义钉死）。
- **目标文件**：`langs/core/assets/std/core.zio`、`langs/core/src/builtins/{numeric,strings,predicates}.rs`、gensym/时间原语落点由 ADR-035 指定（新域文件或既有域）；新增 `tests/stdlib_surface_contract.rs`。
- **真实前置**：ADR-035 已采纳；AR-01 的 P1 已落地（char->string 已存在则不重复）。
- **行为验收命令**：`cargo test -p zio-core --test stdlib_surface_contract`；`cargo test -p zio-core`；`cargo run -p zio-cli -- self-build --verify`。合同对每个新名覆盖"存在 + 基本语义 + 类型化拒绝"三件套（ gensym 另验两次调用同一性不同）。
- **产出／不做**：高优先缺口一次清完并进 feature-matrix；不加多 arity（单 arity + rest 纪律）；不动既有名（`str-split` 参数序等差异保持现状，由 AR-05 文档化）；不引入惰性序列。

## AR-03：stdlib 中优先切片

- **输入设计**：审核报告 §2.4 中优先缺口；[ADR-036](../docs/adrs.md)（中优先 API 面）。
- **目标文件**：同 AR-02 域（含 `apply`/`sort` 所在 native 文件）；扩展 `tests/stdlib_surface_contract.rs`。
- **真实前置**：AR-02 已合入；ADR-036 已采纳。
- **行为验收命令**：同 AR-02；`case`/`letfn`/`as->`/`cond->`/`dotimes` 宏另需经编译路径的端到端用例（宏展开 → VM 执行 → 结果校验）。
- **产出／不做**：中优先缺口清完；`case` 为宏展开语义（非编译期跳转表），文档标注；`apply`/`sort` 只向后兼容扩展，不改既有两参调用方。

## AR-04：词法面扩展（hex/binary/下划线数字、块注释）

- **输入设计**：审核报告 §2.1/§2.4 词法缺口；[ADR-037](../docs/adrs.md)（字面量文法与明确不做项）。
- **目标文件**：`langs/core/src/reader/{lexer,reader}.rs`、`langs/core/assets/interpreter/reader.zio`（双面同步）、扩展 `tests/syntax_atom_contract.rs` 或新增合同。
- **真实前置**：ADR-037 已采纳；AR-01 的 P3 已落地（`#` dispatch 集合已类型化，`#|` 加入已知集合）。
- **行为验收命令**：`cargo test -p zio-core --test syntax_atom_contract`（或新合同）；`cargo test -p zio-core`；`cargo run -p zio-cli -- self-build --verify`。合同覆盖：`0xff`/`0b1010`/`-0xff` 数值语义与十进制等价、`1_000_000` 分组、非法 `_` 位置拒绝、`#| ... |#` 嵌套注释、两 reader 行为一致（同一组探针）。
- **产出／不做**：不实现 `#_` discard、`#\uxxx`、radix 字面量、正则、tagged literal（ADR-037 明确不做）；不改浮点文法；符号内 `_` 不受影响。

## AR-05：语义陷阱清单进文档

- **输入设计**：审核报告 §2.3 六项陷阱 + ADR-033/034/035/036 产生的语义注记。
- **目标文件**：`book/syntax-reference.md`（"当前规则/边界"标注）、`book/language-reference.md` 受影响条目、`plan/feature-matrix.md`。
- **真实前置**：AR-01~04 已合入（陷阱清单按修后状态写，P3/#tag 条目已变为"类型化拒绝"）。
- **行为验收命令**：文档中每个标注的例子用 CLI 实跑核对输出（拒绝以"例子实跑 + 断言输出"为准）；`bash tools/project-status.sh --check`。
- **产出／不做**：`mod` 截断语义、`get` 两参缺键、`=` 跨宽度 false、`str-split`/`str-join` 参数序、`set!` 创建绑定、未知字符串转义保留原文、`(str #\a)` 可读形式（与 Clojure 差异）、`(1 . 2)` 点对文本歧义——逐项显式标注；不改变任何语义、不把"差异"写成"待修复"。

## AR-06：VM 调用协议改造

- **输入设计**：审核报告 §5.3 归因（~34% 实参 im::Vector 构建 + ~20% 通用调用机器）、§5.5 路线第 1 条。
- **目标文件**：`langs/core/src/vm/engine.rs`（call_value/apply 路径）、`src/vm/types.rs`、相关 native 派发点；开工前先以 ADR-038 记录新调用协议（实参借用操作数栈切片/小 Vec 直传、native 直通派发），涉及公开签名才写。
- **真实前置**：AR-01 的 P2 已落地（锚点可信）； Criterion 基线（sum_loop_unit / fib / fn_call / map）已按修后基准记录。
- **行为验收命令**：`cargo test -p zio-core`（全绿，尤其 continuation/dynamic_wind/pause_resume/vm_condition 合同——调用协议改造不得动快照语义）；`cargo bench -p zio-core --bench zio_bench` 前后对照；`bash tools/bench.sh` 冷窗口复测。
- **产出／不做**：对照数据进执行记录（目标：907ns/iter 显著下降，§5.5 估计 ~50% 时间可消）；不引入 JIT、不改语义、TCO（2M 帧）与 multi-shot 续体行为逐合同保持。

## AR-07：调用点缓存与全局预解析

- **输入设计**：审核报告 §5.3（~9% 字符串 key 全局查找）、§5.5 第 2 条。
- **目标文件**：`langs/core/src/vm/{convert,frontend,engine}.rs`；ADR-039 记录缓存失效键（模块重定义/宏变化/`set!` 语义）。
- **真实前置**：AR-06 已合入并记录新基线。
- **行为验收命令**：`cargo test -p zio-core --test vm_loader_contract`（重定义/宏变化后不复用错误产物）；`cargo test -p zio-core`；Criterion 对照。
- **产出／不做**：编译期可解析全局名编为常量槽索引 + 运行时版本校验；不改逐 form 装载语义（WP-02 合同）；不做跨模块推测缓存。

## AR-08：Value 表示瘦身

- **输入设计**：审核报告 §5.4 第 1 条（72B/值，im::Vector 内联 64B）、§5.5 第 3 条。
- **目标文件**：`langs/core/src/value.rs` 及全部 match 点、`src/vm/{types,wire,convert}.rs`、`src/image/`；ADR-040 记录表示选择（im 集合句柄装箱，镜像/wire 外部格式不变）。
- **真实前置**：AR-06/07 已合入；`size_of::<Value>()` 前后测量进执行记录。
- **行为验收命令**：`cargo test -p zio-core`（image/harness/self_hosting 合同重点）；`cargo run -p zio-cli -- self-build --verify`；Criterion 对照 + bench.sh 冷窗口。
- **产出／不做**：目标 Value ≤ 24–32B；不做 NaN-box（后续可另议）、不装箱小整数（ADR-031 约束延续）、不改镜像字节格式。

## AR-09：取指瘦身

- **输入设计**：审核报告 §5.5 第 4 条（非克隆取指 `&Instruction` + 边界检查收紧）。
- **目标文件**：`langs/core/src/vm/engine.rs` run_loop。
- **真实前置**：AR-08 已合入；此项为收尾杠杆，单独对照记录。
- **行为验收命令**：`cargo test -p zio-core`；Criterion 对照；`bash tools/bench.sh`。
- **产出／不做**：非克隆取指与收紧后的边界检查；不为微优化引入 unsafe；borrow checker 若使非克隆取指在保持快照语义下不可行，记录受限原因并以最小克隆替代，不硬改快照结构。

## 执行记录

### 2026-11-08 · 批次 1（AR-01）——完成

- revision：c4e75a5；三个子代理并行（文件互斥），分片提交 07a3ff4（P2）/ 144fae3（P1）/ c4e75a5（P3）。
- **P2**：`sum_loop_unit` 空程序 10.92µs → 13.955ms（10000 迭代，1000/10000 迭代 1.362/13.955ms 线性缩放确认）；stage0 `loop_*` 改名 `countdown_*` 并新增真 loop 版本（countdown 与 loop/recur 是两个测量轴，前者是 §5.2 "AST 1.73µs/调用帧" 锚点唯一来源）；`cons_chain_100` 名实不符改 `cons_chain_5`（实际链长 5）。bench.sh 跨语言数字不受原缺陷影响（recur 本就在真分支）。
- **P1**：`(char->integer #\a)` 经编译路径 35→97；`#\中`→20013（多字节字面量自宿 reader 本就支持，ADR-033 合同留 canary）；`(str #\a)` 保持 `"#\a"`；7 用例合同红→绿；`self-build --verify` exit 0。
- **P3**：`#car`/`#tag` 等未知 dispatch → `unknown dispatch` 类型化错误（span 四项可观察）；`#'x` 补齐 quote 糖（此前两面均报错）；`a#b` 单 token 符号（此前被 `#` 断词拆开）；`#"str"` 既有拒绝不回归；Rust/自宿双面 span 逐字节相等；10 用例合同红→绿。
- **验收门**：`cargo test -p zio-core` 19/20 套件 424 测试绿；`self_hosting` debug 为**既有非确定性栈溢出**（2MB 测试线程栈 + debug 递归深度；P1 代理 stash 后复现，release 4/4），标准验收口令定为 `RUST_MIN_STACK=33554432 cargo test -p zio-core --test self_hosting` → 4/4（946.72s debug）；不扩大代码栈（遵守套件头注释纪律）。`self-build --verify` exit 0。
- 未测边界：Criterion 缩样本数字受机器负载波动，AR-06 起以同机连续前后对照为准。

（AR-02 起各批次续写于此。）

### 2026-11-08 · 批次 3 基线（AR-06 开工前）——release Criterion，同机连续

- AR-02~05 全部合入后（45e808c）录制，磁盘瞬时写满已清理（target/debug/incremental 8.1G + profiling 副本）后重跑，exit 0，27 项现役基准全录。
- **AR-06 锚点**：`vm_execute_precompiled/sum_loop_unit` **13.646ms**（10000 迭代 ≈ 1.365µs/迭代）、`vm_execute_precompiled/recursion_unit` **1.011ms**、`vm_execute_precompiled/macro_unit` **7.316µs**；编译轴 `vm_compile/sum_loop_unit` 3.880ms；生产窗 `production_run_source/sum_loop_unit` 17.824ms（= 编译 3.88 + 执行 13.65 + 装载，自洽）。
- AST 对照轴：`stage0_ast/countdown_10k` 20.605ms、`stage0_ast/loop_10k` 17.715ms、`stage0_ast/fn_call` 1.593µs。
- 注：criterion 目录中的 `cons_chain_100` 为 AR-01/P2 改名前历史残留，非现役基准；后续对照一律以本表名称为准。

### 2026-11-09 · 批次 3 · AR-06——完成

- revision：6617dbd；两阶段（A 实参借用直传 → B run_loop 直通派发），39 文件 +410/−374。
- **机制**：`NativeFn` 实参签名拥有权 `im::Vector<Value>` → 借用 `&[Value]`（im 15.1 无切片出借，内部调用管线按 ADR-038"等价借用视图"条款整体换 `Vec<Value>`：call_value/apply/invoke 系/TailResult/Env::bind/解释器调用点）；`Call/TailCall` 对 NativeFunction 目标以 `&stack[start..]` 直通派发（被调者位于实参之下，`stack[start-1]`），不经 TailResult 打包。7 处确需拥有权的 native 显式 clone（GF 方法组合实参重放、restart 载荷、list/vector 构造等，清单见代理报告）。
- **锚点前后（release Criterion，同机连续；污染窗口已废弃重测）**：sum_loop_unit 13.646ms → 7.991ms（1365 → 799ns/迭代，**−41.5%**）；recursion_unit 1.011 → 0.580ms（−42.7%）；macro_unit 7.316 → 6.996µs（−4.4%，Macro 走原路径，符合预期）；production_run_source/sum_loop_unit 17.824 → 11.379ms（−36%）。
- **AST 对照轴连带下降**（授权内）：countdown_10k 20.605 → 11.519ms、loop_10k 17.715 → 10.844ms——阶段 A 明确迁移了解释器 native 调用点，非解释器逻辑变化。
- **bench.sh 冷窗口**：sum_10M 9768 → 4833ms（−50.5%）、fn_call_10M 13002 → 6747ms（−48.1%）、map_1000×1000 3663 → 2450ms（−33.1%）、fib_30 2920 → 1501ms（1062 → 518ns/调用）。
- **门禁**：528 测试 27 套件全绿（continuation/dynamic_wind/pause_resume/vm_condition/heap_lifecycle/self_hosting 重点盯防）+ self-build --verify + zio-js + `cargo check --workspace --all-targets` + wasm32 check，全部 exit 0。
- 行为探针：`(map inc [1 2 3])`、10 万层隐式自尾调用、loop/recur 正常；`recur` 不绑定 fn 帧（仅 loop 帧）为既有文档语义，错误类型化带 span，非本包回归。
- 残余：§5.3 估 ~50% 可消，实测主锚点 −41.5%；剩余在闭包调用路径与 native 体自身工作——AR-07（调用点缓存）与 AR-08（Value 瘦身）接力。

（AR-07 起续写于此。）

- revision：4a23f97。AR-02（d5cb3ca）与 AR-04（3673399）双代理并行（文件互斥；首轮并发派发被限流，AR-02 由续派代理对既有在途实现逐行复核 ADR-035 后补齐红→绿证据链），AR-03（30bd7a4）由同一 stdlib 代理续作，AR-05（4a23f97）文档代理收尾。ADR-038 另行采纳（8321bd4，AR-06 前置）。
- **AR-02**：19 个新名（abs/min/max/not=/gensym/now-ms/monotonic-ms/number->string/string->string->char 系 natives + when/unless/every?/some/reverse/merge/update/update-in/contains?/format），15 用例合同红→绿；严格语义按 ADR-035（merge 非 map 拒绝、update 缺键拒绝、string->number 失败拒绝）；gensym 进程内计数器唯一名。persistent.zio 自带宽松版 merge/contains? 与 core 严格版共存，require 路径走 core，差异留文档（已由 AR-05 处理）。
- **AR-03**：又 25 名（hash-map/apply 混插/sort 双形式/bit-*/rand 系/char 比较 + zip/concat/flatten/partition/group-by/frequencies/interpose + case/letfn/as->/cond->/cond->>/dotimes 宏），合同 15→34 用例红→绿，宏组含编译路径端到端；**实现期合同抓出三个真宏坑**（`& body` 是空 list 非 nil、cond-> falsy 后续体中断、dotimes recur 供参不足）——合同先行纪律的直接收益。
- **AR-04**：0x/0X/0b/0B + `_` 分组 + 嵌套块注释 `#| |#`，越界走 ADR-028 精确 bigint 路径（0xfffffffffffffffff 实测 2⁶⁸−1），非法分组/未闭合注释类型化拒绝；Rust 与自宿 reader 双面一致（`:integer-literal` 标量桥接），12 用例合同。
- **AR-05**：12 项语义陷阱进两书（全部例子 CLI 实跑核对），`tools/project-status.sh --check` ok；status.md 重生成（Rust tests 579→643、native bindings 107→132）。
- **验收门（每切片）**：`RUST_MIN_STACK=33554432 cargo test -p zio-core` exit 0（27 套件全绿）+ `self-build --verify` exit 0（stdlib 新名与 6 个新宏进入自举固定点）+ CLI 逐条探针。
- 未测边界：rand/rand-int 只断言值域与类型（不作分布断言）；持久化库与 core 的 merge 差异为文档化共存而非合并。

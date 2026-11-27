# 审核整改工作包（AR 系列）

来源：[2026-11-08 语法与性能审核](2026-11-08-syntax-performance-audit.md)（下称"审核报告"）。AR 系列与 [work-packages](work-packages-wp-series.md) 的 WP-08~14 路线**并行编号、互不占用**；实施纪律相同：先定细则（ADR）→ 失败合同 → 最小完整实现 → 全量回归 → 文档/矩阵更新 → 分片提交。本文是实施合同，不在文档中预造尚不存在的公开 API；每包产出含更新后的 `plan/feature-matrix.md` 受影响条目与执行记录（见文末）。

## 批次划分

- **批次 1（正确性，AR-01）**：三处缺陷并行修复（三个子代理，文件互斥）。**P2 基准锚点必须先于任何性能工作落地**，否则 AR-06~09 的前后对照没有可信基线。
- **批次 2（语言面补齐，AR-02~05）**：stdlib 两切片（同一代理串行，共享 core.zio）‖ 词法扩展（独立代理）‖ 语义陷阱文档（独立代理）。
- **批次 3（执行面，AR-06→09）**：串行执行，每步 Criterion 前后对照 + `tools/bench.sh` 冷窗口复测 + 全部合同绿后才进入下一步。

**批次验收门槛（每批通用）**：`cargo test -p zio-core` 全绿（含新增合同）；`cargo run -p zio-cli -- self-build --verify` 通过（凡触及 assets/ 或编译器）；性能批另有 Criterion 对照。提交粒度：每个缺陷/切片一个 commit，中文 conventional 风格；**不推送**（推送待用户指令）。

## AR-01：审核缺陷修复（P1 字符编译、P2 基准反置、P3 dispatch 一致性）

- **输入设计**：审核报告 §2.2 缺陷清单、§6.1/6.2 建议；[ADR-033](../../design/adrs.org)（字符/字符串显式转换，`str` 对字符保持可读形式）、[ADR-034](../../design/adrs.org)（`#` 起始 token 仅接受已知 dispatch）。
- **目标文件**：`langs/core/benches/zio_bench.rs`（P2）；`langs/core/src/builtins/strings.rs`、`assets/compiler/compiler.zio`、新增 `tests/compiled_literal_contract.rs`（P1）；`langs/core/src/reader/{lexer,reader}.rs`、`assets/interpreter/reader.zio`、新增 `tests/reader_dispatch_contract.rs`、`book/syntax-reference.md` 词法节（P3）。
- **真实前置**：ADR-033/034 已采纳（本包开工前已入库）。
- **行为验收命令**：`cargo test -p zio-core --test compiled_literal_contract`；`cargo test -p zio-core --test reader_dispatch_contract`；`cargo test -p zio-core`；`cargo bench -p zio-core --bench zio_bench -- --test`；`cargo run -p zio-cli -- self-build --verify`。P1 合同覆盖 ASCII/命名字符与容器内字符保值（多字节字面量若 reader 不支持则记录该边界）；P3 覆盖 `a#b` 仍合法、`#"str"` 既有拒绝不回归；P2 修后 `sum_loop_unit` 输出 49995000 且耗时随循环量缩放。
- **产出／不做**：三处缺陷闭合、基准锚点可信；不借机改 `str` 全局语义（ADR-033 已裁决）、不实现块注释/`#_`（AR-04）、不动 VM、点对文本歧义仅文档化（见 AR-05）。

## AR-02：stdlib 高优先切片

- **输入设计**：审核报告 §2.4 高优先缺口；[ADR-035](../../design/adrs.org)（高优先 API 面，名称与语义钉死）。
- **目标文件**：`langs/core/assets/std/core.zio`、`langs/core/src/builtins/{numeric,strings,predicates}.rs`、gensym/时间原语落点由 ADR-035 指定（新域文件或既有域）；新增 `tests/stdlib_surface_contract.rs`。
- **真实前置**：ADR-035 已采纳；AR-01 的 P1 已落地（char->string 已存在则不重复）。
- **行为验收命令**：`cargo test -p zio-core --test stdlib_surface_contract`；`cargo test -p zio-core`；`cargo run -p zio-cli -- self-build --verify`。合同对每个新名覆盖"存在 + 基本语义 + 类型化拒绝"三件套（ gensym 另验两次调用同一性不同）。
- **产出／不做**：高优先缺口一次清完并进 feature-matrix；不加多 arity（单 arity + rest 纪律）；不动既有名（`str-split` 参数序等差异保持现状，由 AR-05 文档化）；不引入惰性序列。

## AR-03：stdlib 中优先切片

- **输入设计**：审核报告 §2.4 中优先缺口；[ADR-036](../../design/adrs.org)（中优先 API 面）。
- **目标文件**：同 AR-02 域（含 `apply`/`sort` 所在 native 文件）；扩展 `tests/stdlib_surface_contract.rs`。
- **真实前置**：AR-02 已合入；ADR-036 已采纳。
- **行为验收命令**：同 AR-02；`case`/`letfn`/`as->`/`cond->`/`dotimes` 宏另需经编译路径的端到端用例（宏展开 → VM 执行 → 结果校验）。
- **产出／不做**：中优先缺口清完；`case` 为宏展开语义（非编译期跳转表），文档标注；`apply`/`sort` 只向后兼容扩展，不改既有两参调用方。

## AR-04：词法面扩展（hex/binary/下划线数字、块注释）

- **输入设计**：审核报告 §2.1/§2.4 词法缺口；[ADR-037](../../design/adrs.org)（字面量文法与明确不做项）。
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

### 2026-11-09 · 批次 3 · AR-07——完成

- revision：d75327b（记录补写于 2026-11-10，原文见提交信息与 ee9b463 ADR-039 采纳记录）。
- **机制**：全局查找调用点缓存（ADR-039）：`Global(String)` → `Global(u32)` 槽索引，模块槽表解码期分配（wire JSON 与 MODULE_VERSION 不变）；`Env` 加代际计数器，5 个变异键（set/def/define-macro/import 系）完备失效；证据校验失败静默回退零分配查找（ADR-039"不因缓存报错"）。
- **锚点前后**：sum_loop_unit 789 → 701ns/迭代（−11.1%）；recursion_unit −15.1%。
- **门禁**：538 测试全绿；heap_lifecycle 合同实施期抓出缓存值住 Gc-traced env 桶仓的 artifact 环并当场修正；新 global_slot_contract 10 用例；自举固定点零回归。

### 2026-11-09 · 批次 3 · AR-08——完成

- revision：6f16b3d（记录补写于 2026-11-10，原文见提交信息）。
- **机制**：Value 表示瘦身（ADR-040）：List/Vector 句柄装箱 `Arc<im::Vector>`、`NativeFn` 装箱 `Arc<NativeFn>`（实测驱动），`Value` 72B → 32B（`const` 断言永久钉住 ≤32，value.rs:367-370）；Map 已指针级不动；`Trace` 穿透 Arc blanket impl；wire/镜像字节零变化（image_contract + self-build 双实证）。
- **锚点前后**：27 项基准全部改善——主锚点 sum_loop_unit 701 → 589ns/迭代（−16.96%），recursion −12.2%，编译轴 −14.1%。
- **门禁**：56 文件 +651/−571，全量测试绿（含 image/harness/self_hosting 重点盯防）。


### 2026-11-10 · 批次 3 · AR-09——完成

- revision：本分支 refactor/sicp-r2 首个提交（基线 7d109a0）；半途在制品（Outcome 协议迁移断裂，6 处编译错误）由本轮收尾完成，非重写。
- **机制**：取指瘦身——活跃函数记录缓存 `fn_record`（帧的 (module, fn_index) 变化点才重derive，热路径每指令一次 code-vector 查找替代 functions+code 两次查找），取指借用 `&Instruction` 替代 clone；fuel 计费与 pause 轮询融合为单次虚调用 `tick()`（计费仍严格先于轮询，拒绝仍先于捕获，`EvalEngine` 默认实现位等价，AST 面未改调用点）；派发闭包不得写 `module`（fn_record 借用它）——编译调用经 `Outcome::Call/Tail` 把帧切换携带出闭包，循环侧以 `mem::replace` 把旧 module MOVE 进 caller 帧（每调用省一次 Arc clone）。
- **收尾补漏**：tail 臂补回 `source_id = next_source;`（在制品迁移时丢失，影响错误 span/调试信息）。
- **Criterion 前后对照（release，同机连续，ar08-head → ar09-fix）**：`vm_execute_precompiled/sum_loop_unit` 6.118 → 5.706ms（**−6.7%**，主锚点 612 → 571ns/迭代）；`vm_execute_precompiled/recursion_unit` 451.9 → 427.4µs（−5.4%）；`production_run_source/sum_loop_unit` 8.949 → 8.500ms（−5.0%）。vm_compile 轴 +0.0~+1.2%（噪声带内）；AST 轴首测 fn_call/gf_dispatch 出现 +3.0~3.6% 疑似回归，**复测证伪**（三锚点回至基线水平，fn_call 1246ns 低于基线 1255ns），定性为测量噪声——AST 面代码路径位等价（tick 仅新增，未改既有调用点）。
- **门禁**：`RUST_MIN_STACK=33554432 cargo test -p zio-core` 全绿（continuation/dynamic_wind/pause_resume/vm_condition/heap_lifecycle 重点盯防——调用协议改造不得动快照语义）；`self-build --verify` exit 0。
- **不做**：不引入 unsafe；快照/暂停语义零改动（Outcome 携带的状态与原内联赋值逐字段相等）。

---

# 二轮 SICP 审核（2026-11-10）：R/D/P 系列

来源：[2026-11-10 三镜头审核](2026-11-10-sicp-triple-audit.md)（语言设计 D-x / 代码实现 I-x / 性能 PF-x，下称"三轮审核报告"）。纪律与 AR 系列相同：行为保持、合同看护、每片独立提交、Criterion/测量片单独对照窗。进度台账：`plan/history/2026-11-10-sicp-r2-refactor-state.md`（每片完成后更新状态与心跳）。

## R 系列（实现重构；来源：三轮审核报告 Part 2 的 I-x 与 §4 分片）

- **R1 ✅ 收尾 AR-09**：完成 Outcome 协议迁移 + 补写 AR-07/08/09 执行记录。已完成，见上文 AR-09 记录（含 −6.7% 主锚点对照与噪声证伪）。
- **R2 cleanup 去重**：提取 `run_cleanup_fns`（module, fns, locals, env, engine → Option<EvalError>）与 `combine_cleanup_failure`，`Instruction::EndUnwindProtect`（engine.rs:1404-1427 一带）与 `DynStep::RunCleanup`（1783-1815 一带）共用；`WithCleanupError` 合成块两份（1804-1814、1819-1824 一带）同并。验收：vm_condition_contract §4/§5 全部 + dynamic_wind_contract 全绿，行为逐字节等价（首错保留、cleanup 失败不吞原错误）。
- **R4 死代码清理**：删 `do_let_inner` 的 `sequential` 参数与不可达 else 分支（letloop.rs，两处调用点均传 true）；删 `ZIO_PROBE_ARITY` 环境钩子（env.rs:340-344，库代码 debug 印刷）或移至 debug_assertions；删 loader.rs bootstrap 名称收集中的 `"defmacro-rules"` 死名（全仓无此形式）。验收：special 单测 + self_hosting + 自举固定点。
- **R3 测试迷你 reader 收敛**：三份逐字拷贝（eval.rs:671-869、special/control.rs:164-321、special/letloop.rs:160-317，约 530 行）收敛为 `#[cfg(test)]` 共享模块（src/testing.rs 或同型），一处实现三处引用；不扩测试断言（control/letloop 版缺 `` ` ``/`~` 分支——补分支属扩展，另列）。验收：既有 src 单测全绿，断言零改动。
- **R5 engine 观测/符号臂提取**：`Instruction::Call` 臂观测块（engine.rs:1035-1080 一带）→ `report_compiled_call`；Return 臂教学报告 → `report_return`；符号提取模式 4 处重复（1318/1482/1502/1522 一带）→ `symbol_operand(value) -> Result<String>`；`engine_identity` 裸指针表达式 2 处（674、1544 一带）→ 单一函数 + 胖指针身份注释。验收：全量合同绿；观测仅在 active 时执行（冷路径无影响），fault_pc 与 TeachingCall 字段逐字段保持。
- **R6 run_loop 指令族拆分**：引入 `RunState<'a>`（module/fn_index/locals/env/stack/handlers/error_envs/pc/calls/dyn_frames/fn_record），按指令族拆执行函数（stack_ops/call/dynamic/condition 系），Outcome 协议不变，fault_pc 语义与 unwind 边界逐点保持。**最大一片，须单独批次**：Criterion 全锚点对照（不劣化）+ bench.sh 冷窗口复测（顺带补 AR-07 以来缺的冷窗记录）。前置：R1/R2/R5 已合入。
- **R7 打印/Display 去重**：pretty_print 的 List/Vector 分支（value.rs:733-801）提取 `pretty_seq(f, items, open, close, indent)`；EvalError::Display 22 臂位置后缀拼接统一 helper（error.rs:239-340+）。验收：输出逐字节不变（fmt.rs 13 打印测试 + reader_dispatch span 断言）。
- **R8 文档/合同补强**：(a) syntax-reference 增"保留名"节（37 特殊形式名 + 单一来源说明，I-8），可选合同钉"defmacro 同名拦截"；(b) wire rename 表 ↔ Instruction 变体数防护测试（S-4）；(c) meta_interpreter_contract 补 call-cc/dynamic-wind 拒绝形态探针（红）→ evaluator.zio `zi-e-special` 补 4 行同文案类型化拒绝（绿）——S-1 修复，本轮唯一语义改动片，独立提交并记录。

## D 系列（设计整改；来源：三轮审核报告 Part 1 的 D-x/O-x）

- **D-2**：compiler.zio `zc-let` loop 分支补单表达式检查（对齐 letloop.rs:96-102 / evaluator.zio:732 文案），toolchain_contract 或新合同补"多 form loop body 编译路径类型化拒绝"红→绿；self-build --verify 复核固定点。
- **D-6**：pipeline.zio 头注释报错时点统一为"运行期报错（展开期 ExpandError 为 Planned）"，与 feature-matrix 一致，一行。
- **D-5**：language-reference 增"相等与身份"小节：eq?/eqv?/equal?/= 四谓词表 + "'=' 非数值对走结构比较"显式条目 + cell/package/continuation 堆身份裁决汇总。
- **D-4**：局部 defmacro"仅顶层"边界进两书宏节（AR-05 风格，一句话 + 实跑核对）。
- **D-1（含 O-4）**：sicp-guide 修后重跑与改写——§2.4 call-cc 改"全位置可用（continuation_contract 形态矩阵）"、§2 对照表与 §5.5 更新为"stdlib 已提供 ADR-041 三组原语"、§2.2/2.3/2.5 标"教学绕道，生产用 stdlib"；S7 增 call-cc 版 amb（CPS 版保留为对照）。例子逐条 fresh CLI 实跑核对。
- **进 WP 路线（本轮不做，记录归口）**：D-3（元面 HOF 拦截改"仅目标闭包、其余委托 native"）、O-1（stdlib 通用操作协议化，ADR 先行）、O-2（操作表原语）、O-5（动态绑定：先措辞降级）、O-3（stream 误用边界 + stream?）、O-6（两种空的正式裁决）。

## P 系列（性能小包；来源：三轮审核报告 Part 3 的 PF-x；全部 Criterion 单独对照窗）

- **P-1（PF-1+PF-6 卫生包）**：观测门内移（callee_name 克隆挪进 is_active/teaching 分支，engine.rs:1037 一带）+ verify/resolve_slot_target 引用化遍历（2442-2464、2404-2434 一带，只克隆命中层）。验收：recursion/fib 轴对照（预期 −3~7%）+ 全量合同绿。
- **P-2（PF-5 code/constants slice 化）**：解码期 `Vector<Instruction>` → `Box<[Instruction]>`（constants 同型），wire 与枚举不变，validate_function 一次转换。验收：主锚点对照（预期 −5~13%）+ image/self_hosting（镜像字节不变）。
- **P-3（PF-3 实参直迁）**：bind_locals 增"从 drain 迭代器直迁"变体，静态 arity 相等（非 rest）时跳过运行时 arity 分支；错误路径（wrong_arg_count）信息不变。验收：recursion/fib 对照（预期 −3~6%）+ continuation 合同。
- **P-4（PF-2 fuel 块计费）**：**合同先行**——先立细则（块粒度 N=16-64、取消/预算读取滞后 ≤N、fuel_ceiling 拒绝点移动、暂停捕获点保持每指令、benchmarks.md 预算层注记），再实现 run_loop 本地计数器 + `spend_fuel_by(N)`。验收：bounded_execution/预算合同修订后全绿 + 主锚点对照（预期 −8~20%）。
  - **P-4 合同修订记录（2026-11-10，先于实现）**：块粒度定为 **N=16**（`vm::FUEL_BLOCK`，engine.rs 导出）。受影响合同与各自修订：
    1. **`context.rs` `EvalEngine::tick`（AR-09 融合 tick）拆分**：燃料计费移至 run_loop 块计费——每 16 条指令一次 `spend(16)`，经现有 `EvalRuntime::spend` 通道（不新增计费接口）；pause 轮询拆为 `EvalEngine::pause_due()`（默认实现 = 原 tick 的轮询半 `pause_request().capture_ready()`），**保持每指令轮询**（ADR-032 捕获点不变）。块边界上计费仍严格先于轮询——拒绝仍先于捕获；tick 方法本体移除（其"每指令一次虚调用"前提随块计费失效）。
    2. **取消/期限/超限拒绝点移动**：cancel/deadline 检查在 `spend_fuel_by` 内，随之由每指令移至块边界——取消响应与 deadline 触发滞后 ≤16 条指令（harness_contract §9 "next fuel checkpoint" 的可观察点即块边界，<5s 延迟断言不受影响）；**fuel_ceiling 拒绝不再指令级精确**：超额执行 ≤N−1 条指令后在块边界被拒，meter 为整块（>ceiling、≤ceiling+N）。
    3. **fuel_spent() 读取滞后**：中途读取滞后 ≤N−1；run_loop **正常退出与暂停捕获点冲账**（pending 尾块 best-effort spend——计账写入不拒绝已完成运行，错误 unwind 路径不冲账）——运行边界与暂停时刻的 meter 精确到已执行指令（CLI `steps_spent() >= limit` 复核与 harness 运行边界读取保持精确）。
    4. **暂停捕获点保持每指令**：ADR-032 freeze 语义、快照 pc/fault_pc 语义零变化；捕获点冲账后恢复，同一 Observation 预算继续（无退款、无重置），计数器按激活本地重启。
    5. **不动面**：AST 面计费（eval.rs 每节点 spend(1)）、外层 run 计费点、depth 计费、`Observation::spend_fuel_by` 本体（cancel→deadline→ceiling 顺序）——P-4 只改 VM 每指令路径的计费节奏。
    6. **受影响合同与修订**：`vm/tests.rs::fuel_charged_per_instruction` 改名 `fuel_charged_on_the_same_engine`（名字不再钉每指令粒度，断言零改动）；新增 `fuel_refusal_lands_on_a_block_boundary`（红→绿：纯 VM 拒绝 run 的 meter 为整块、>ceiling、≤ceiling+N；旧实现 meter=ceiling+1 即红）；bounded_execution / harness_contract / pause_resume_contract / continuation_contract 均为不等式或延迟断言（无精确步数断言），实测全绿、断言零改动，仅以本记录为计量粒度的解释依据；`benchmarks.md` 预算与取消层加一行注记。
  - **P-4 执行记录（2026-11-10 · 完成）**：实现形态——run_loop 本地 `fuel_block: u64` 计数器，每 16 次派发一次 `engine.spend(FUEL_BLOCK)`（经现有 `EvalRuntime::spend` 通道，无新计费接口），pause 轮询拆为 `EvalEngine::pause_due()`（每指令，仅外层循环捕获不变）；外层 Return 出口与暂停捕获点 best-effort 冲账尾块（错误 unwind 不冲账）。红→绿实证：旧实现下 `fuel_refusal_lands_on_a_block_boundary` meter=101（101%16=5）红；实现后 meter=112（100+12，整块）绿。验证门：`RUST_MIN_STACK=33554432 cargo test -p zio-core` 全量 563 绿 exit 0；`self-build --verify` exit 0。Criterion 同机同窗对照（`p4-fix` vs `p4-head`，r6-split 跨窗漂移 +2~6% 已证不可比）：主锚点 `vm_execute_precompiled/sum_loop_unit` 444.8→431.1 ns/迭代（**−3.08%**），`recursion_unit` 328.2→316.1 µs（**−3.69%**），`production_run_source/sum_loop_unit` −2.79%；**实测低于 PF-2 预估下限 −8%**——PF-2 的 3-8ns/RMW 估计对本机（Apple Silicon，无竞争 relaxed fetch_add ≈1-2ns）偏高，块计费物理上限即 15 次 RMW+分支 ≈ 20-30ns/迭代，实测节省 ~14ns/迭代与之一致；AST 对照轴同窗漂移 +0.1~+6.5%（p4-fix 窗整体偏慢 ~1-2%），漂移调整后真实改善估 ~−4~5%。macro_unit +2.24%（6.4µs 小单元噪声带）。
- **测量补课（零代码）**：AR-09 提交后补 bench.sh 冷窗口一轮（AR-07 以来缺）；26 项基准逐项数字进执行记录（消除"27 项全改善"式汇总）。
- **WP 路线归口（本轮不做）**：PF-4（常量物化）、PF-10（逐 form artifact 直通）→ WP-04；PF-7（stdlib 预编译，估 −25~50%，固定点/冷启动/装载三面风险）→ 新 WP 立项；PF-8（Gc 句柄去 Rc）→ 待长会话基准存在后议；PF-9 → 不单独做（P-4 落地时顺带评估）。

## 批次顺序

R2 → R4 → D-2 → D-6 →（以上文件互斥可混批）→ R3 → R5 → R7 → P-1 → P-2 → P-3 → R6（独立批次，配冷窗）→ R8 → D-5 → D-4 → D-1 → P-4（合同先行，独立）→ 测量补课 → 推送 + PR。

每片验收通用门：`RUST_MIN_STACK=33554432 cargo test -p zio-core` 全绿；触及 assets/ 或编译器的片加 `cargo run -p zio-cli -- self-build --verify`；测量片 Criterion 同机连续对照。提交：中文 conventional 风格，每片一个 commit。

### 2026-11-10 · 二轮重构 · 测量补课——逐项基准台账（补 AR-07 以来缺口）

- 来源：Criterion 基线 `r6-split`（R6 落地后，release，同机；本表消除"27 项全改善"式汇总）。主锚点链更新：1365→799（AR-06）→701（AR-07）→589（AR-08）→571（AR-09）→**437ns/迭代**（r6-split，R1~R6+P-1..3 累计 −23.9% 于 AR-09 后水平）。
- **bench.sh 冷窗口**（AR-06 以来首窗，2026-11-10，R6 批次内）：Zio sum_10M **2469ms**、fn_call_10M **3592ms**、map_1000×1000 **2011ms**、fib_30 **843ms**（AR-06 后基线 4833/6747/2450/1501ms——AR-07~09 + P-1..3 + R6 累计效果；Rust/Python/Node completed，SBCL skip 未装，exit 0）。

| 基准 | 中位（r6-split） |
| --- | --- |
| `vm_execute_precompiled/sum_loop_unit` | 4.369 ms |
| `vm_execute_precompiled/recursion_unit` | 326379 ns |
| `vm_execute_precompiled/macro_unit` | 6164 ns |
| `vm_compile/sum_loop_unit` | 2.416 ms |
| `vm_compile/recursion_unit` | 4.339 ms |
| `vm_compile/macro_unit` | 2.344 ms |
| `production_run_source/sum_loop_unit` | 7.111 ms |
| `production_run_source/recursion_unit` | 4.865 ms |
| `production_run_source/macro_unit` | 2.457 ms |
| `stage0_ast/add_10_ints` | 1922 ns |
| `stage0_ast/closure_call` | 1057 ns |
| `stage0_ast/cons_chain_5` | 4685 ns |
| `stage0_ast/countdown_1k` | 995338 ns |
| `stage0_ast/countdown_10k` | 9.941 ms |
| `stage0_ast/defstruct_access` | 1070 ns |
| `stage0_ast/defstruct_construction` | 1394 ns |
| `stage0_ast/filter_over_15` | 6718 ns |
| `stage0_ast/fn_call` | 1265 ns |
| `stage0_ast/gf_dispatch_circle` | 1602 ns |
| `stage0_ast/gf_dispatch_square` | 1617 ns |
| `stage0_ast/gf_multi_dispatch` | 2153 ns |
| `stage0_ast/loop_1k` | 938691 ns |
| `stage0_ast/loop_10k` | 9.394 ms |
| `stage0_ast/macro_expand` | 1788 ns |
| `stage0_ast/map_over_15` | 5145 ns |
| `stage0_ast/try_catch_no_error` | 735 ns |

- 已知测量边界：本机跨会话漂移 ±5%（compile 轴首窗 +0.9%→复测 −5.1% 实证）；AST 轴 countdown/map/gf 系噪声带 ±4-6%；疑似回归以 90s 冷却后单锚点复测为准（本轮三次复测均证伪为噪声）。


## B2 性能跟进（2026-11-12，0.4 战役）

- **PF-B2-1（待办）**：ADR-044 B2 落地后 `vm_execute_precompiled/sum_loop_unit` 交错三轮实测 +4.1~5.7%（0.3 同窗口对照）、`recursion_unit` +3.0%。二分实证：头位临时回退旧 `[:global]` 编译后回归不变——成本弥散于 Env 结构增字段、GC trace 新字段与证据链 churn，非头位解析机制。已落地缓解 = fn-epoch 快门 / fns 惰性 Box / `is_empty` 免哈希守卫。后续方向：Env 布局回收（fns 并入 data 的 tag 化 BindingCell）、GC trace 分支优化、证据链 per-site 常量化。
- **预存在缺陷两枚（B2 审计发现，0.3 同败，归属待排）**：VM 面 catch 三元绑定 `e` 在 slot-resolve 错误路径失效（`(try (undef 1) (catch symbol-not-found e …))` → `symbol not found: e`）；AST 面 `make-instance` 不可用（VM 面正常）。

## T2 已知边界（2026-11-13，0.4 战役 S1~S3 关账时如实记录）

- **PF-T2-1（待办）**：perform 在 dynamic-wind before/after thunk 或原生 HOF 回调内无法到达 handle 出口——嵌套 run_loop 的捕获边界（嵌套调用不共享外层 pending 通道），实现为类型化拒绝（"perform outside a handle body" 同域文案），不留未定义行为。S3 复检维持拒绝语义；后续若做「嵌套 run_loop pending 上浮」可解除，须单独论证（对照 WP-06 跨 form 续体先例）。
- **PF-T2-2（待办）**：活动 handle 子句内 session pause 丢弃 pending_resumes——暂停快照不含交付通道状态，恢复后子句内续体仍可调但 scheduler 交付序不保。对齐动作：pending_resumes 进 pause 快照或类型化拒绝二选一，随 ADR-032×ADR-043 对齐专项裁决。
- 复现入口：`langs/core/tests/effect_contract.rs`（wind thunk 边界探针）与 `scheduler_contract.rs`（收割/Capability 回归）；两枚 0.3 预存在缺陷见上节 B2 记录，仍归属待排。

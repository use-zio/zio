# 二轮 SICP 思想审核——语言设计 / 代码实现 / 性能（三镜头合并报告）

- 日期：2026-11-10
- 基线：zio @ 7d109a0（dev），分支 refactor/sicp-r2；上轮整改 AR-01~10 已全部闭合、WP-00~07 已交付
- 方法：三路并行只读审核（子代理），本报告为三份原稿的无改动合并；测量数据由主会话在安静窗口按"同机连续对照"纪律补测
- 与上轮的关系：`plan/history/2026-11-09-sicp-completeness-audit.md`（完备性）与 `plan/history/2026-11-08-syntax-performance-audit.md`（语法/性能）已裁决项不再重复；本轮镜头是 SICP 思想本身（eval/apply 分离、数据导向、闭包性质、元语言抽象、显式控制求值器）

## 0. 主会话实测数据（Criterion，release，同机连续，ar08-head → ar09-fix）

- 主锚点 `vm_execute_precompiled/sum_loop_unit`：6.118 → 5.706ms（**−6.7%**，612 → 571ns/迭代）；`recursion_unit` −5.4%；`production_run_source/sum_loop_unit` −5.0%
- AST 轴首测 +3.0~3.6% 疑似回归经复测证伪（三锚点回落基线水平，fn_call 1246ns < 基线 1255ns），定性为测量噪声
- 27 项基准前后对照无缺失；完整数字见 `plan/audit-remediation.md` AR-09 执行记录

## 结论摘要（三镜头各一条）

1. **语言设计**（§1）：无 P0/P1 缺陷；元素/组合/抽象正交健全，元语言抽象是最强项；弱点在三面语义一致性边角（loop body 分叉最实质）与文档时效（sicp-guide 两处失实）；最大机会是 stdlib 通用操作协议化（SICP 2.4.3 可加性自食其力）。
2. **代码实现**（§2）：语义核心达到或超出 SICP 对生产级 Scheme 的构造要求；需处理的是工程卫生——AR-09 在制品不可编译（已由主会话收尾）、run_loop 1,324 行巨型函数、cleanup 逻辑双份、测试迷你 reader 三份拷贝（~530 行）、死代码三处。
3. **性能**（§3）：主锚点链 1365→799→701→589→571ns；剩余热点排序 PF-1（观测门内移）→ PF-6（验证引用化）→ PF-5（code slice 化）→ PF-3（实参直迁）→ PF-2（fuel 块计费，需合同修订）；最大结构杠杆 PF-7（stdlib 解释态预编译，估 −25~50%）归 WP 路线。

## 整改归口

- R 系列（实现重构，8 片）与 D 系列（设计整改）与 P 系列（性能小包）：合同与验收见 `plan/audit-remediation.md`"二轮 SICP 审核（2026-11-10）"章节；进度台账见 `plan/history/2026-11-10-sicp-r2-refactor-state.md`
- 明确不做项（三报告汇总）：点对/可变 pair、NaN-box、unsafe 去边界、call/cc 快照惰性化、tagged literal、有理化、stage0 教学面微优化、元面实现 call-cc、跨模块推测缓存、合并两套错误边界

---

以下为三份原稿（无改动合并）。



# Part 1 · 语言设计审核

---

# zio 语言设计 SICP 视角审核报告

- 日期：2026-11-10
- 审核范围：语言面设计（非实现质量），以 SICP 核心思想为镜头
- 基线：zio 仓库 dev 分支 @ 7d109a0（含 sicp-remediation 合并与 ADR-042 包分层）
- 方法：只读审核。证据均给出 文件:行号 或文档原文；未运行任何测试或构建。
- 避重说明：已对照 `plan/audit-remediation.md`（AR-01~06 执行记录）与 `plan/history/2026-11-09-sicp-completeness-audit.md`、`plan/history/2026-11-09-sicp-remediation-execution.md`（P1 call-cc 修复 db9c459、AR-10/ADR-041 stdlib 切片 b6f76e7、book 对照章 3caf725 均已落）；上轮已裁决项（点对/可变 pair/通用惰性序列为设计选择、call-cc 非尾位缺陷、stdlib 三原语组）不再作为新发现重复报告。`vm/engine.rs` 的在制品状态（AR-09）未纳入任何发现。

---

## §1 总评

1. 按 SICP 的三问（基本元素/组合/抽象是否齐备且正交），zio 的语言面是健全的：第一类函数与词法闭包、不可变集合、宏、ZOS 多参分派构成正交的三层扩展点（宏管语法、MOP 管行为协议、库管能力组合，docs/language-map.md:23），且文档明确"领域需求不应不断增加核心特殊形式"。
2. 数据的闭包性质基本成立：集合元素可持任意值（含函数、续体、包），组合结果可继续参与组合；已知收窄点是 cons 的 cdr 必须为列表与 `'()`/nil 两种"空"，二者均已在 book/sicp-guide.md §2.1 实证并文档化，属设计选择而非隐性缺陷。
3. 元语言抽象是本次审核的最强项：datum/语法对象/运行时值三域分离（ADR-001）在自宿主 reader/evaluator/expander 中逐字兑现；宏展开只有一份实现（compiler.zio 的 zc-expand 经 zi-expand 调用同一 expander，compiler.zio:522-544），编译器与解释器共享语法规则，没有"第二套宏语义"。
4. 数据导向派发（2.4.3）机制齐备且可加：ZOS 把内建值映射为隐式类（Integer/Vector/List/Map…，langs/core/src/zos/apply.rs:160-183），defgeneric/defmethod + C3 + before/after/around 支持加新类型不改旧代码；libs/std/protocol.zio 的 defprotocol/extend-type 提供了 Clojure 风格的协议入口。
5. 主要的系统性弱点在"三面语义一致性"的边角：自宿主编译器（VM 权威路径）与 stage-0/元循环面在 loop 多表达式 body、局部 defmacro、apply/sort 元面拦截 arity 三处存在可观察分叉（D-2/D-3/D-4），违反 eval-pipeline.md:36 "同一个目标程序从源码、预编译制品或交互入口进入后，运行期含义一致"的自我承诺。
6. 文档与语言面存在两处失实（D-1/D-6）：book/sicp-guide.md 在提交时间上晚于 call-cc 修复与 AR-10 落地，但正文仍宣称"call-cc 只在顶层与尾位置可靠""标准库尚无 cell/stream 原语组"，与其引用的同一 repro 已是绿合同、与 core.zio:605-683 已实现九名直接矛盾。
7. 相等语义（eq?/eqv?/equal?/= 四谓词，含 "=" 对非数值走结构比较"这一可观察行为）在 book 层没有统一合同章节（D-5），language-map.md:27 的"相等与 hash 一致"合同行在可读文档中无落点。
8. 模块化三策略（状态/流/消息传递）中，可变状态（cell + set!）与流（ADR-041 九名）已一等化，消息传递由 ZOS 派发 + 同步 channel 承担；缺的是用户级动态绑定原语与真正并发，两者均有 ADR 级文档（ADR-012/014），属已声明的边界而非隐瞒。
9. stdlib 自身未"自食其力"：conj/pop/into/first 等通用操作用 cond 类型分派（libs/std/persistent.zio:9-24 等），而语言明明提供了可加的 ZOS 派发——这是 SICP 2.4.2 点名批评的写法，也是本报告最重要的机会项（O-1）。
10. 总体判断：语言设计无 P0/P1 级缺陷；风险集中在文档时效与三面一致性收口，修复成本均为 S 级，且修复手段（合同红→绿 + 文档实跑重放）在仓库纪律中已现成。

---

## §2 缺陷清单（Defects）

### D-1 book/sicp-guide.md 两处与当前语言面失实（文档时效缺陷）

- **严重级**：P2（不破坏运行语义，但直接误导 SICP 教学主路径——本书正是上轮审核交付的对照章）
- **证据**：
  1. `book/sicp-guide.md:25`："标准库目前没有内置 mutable-cell、range-list 或 delay/force/cons-stream 原语组"；`:797`（§5.5）："标准库尚无 mutable-cell、range-list、stream 原语组，需要时按 §2 的绕道方式手写"。而 `langs/core/assets/std/core.zio:605-683` 已实现全部九名（make-cell/cell-get/cell-set!、range-list、delay/force/cons-stream/stream-car/stream-cdr，注释标 "ADR-041"），ADR-041（docs/adrs.md:1129-1179）状态"已采纳"，提交 b6f76e7 已落。读者按 §2.3 手写 `(defmacro delay ...)` 会与 stdlib 同名宏遮蔽冲突。
  2. `book/sicp-guide.md:151-188`（§2.4）："call-cc 当前实现只在两种位置满足该语义：顶层 form 直接求值，与尾位置……把它放进更大的表达式——实参位置……会在续体恢复时触发类型化错误"，并给出 `(+ 100 (call-cc (fn [k] (k 5))))` → `Error: not a function: integer 100`；`:797`："记住当前边界：call-cc 只在顶层直接求值与尾位置使用……回溯一律走 CPS"。而 db9c459（2026-11-09 02:14，早于本对照章提交 3caf725 的 02:29）已修复非尾位置恢复栈序，`langs/core/tests/continuation_contract.rs:299-311` 的 `form_matrix_argument_position` 用**同一个 repro** 断言 `105`（含 let-initializer、嵌套、实参位 multi-shot 等 9+ 形态，均红→绿）。
  3. 自证矛盾：指南第 5 行声明"本文全部示例在 2026-11-09 于基线 45e808c …实跑核对"——45e808c 早于修复与切片，章节写的是旧基线的事实，却以"当前边界"口吻发布。
- **SICP 原理依据**：第 4 章 4.3 的 amb 求值器依赖一等续体；第 3.5 节流与 3.3.3 表格是教材的标准装备。教学文档把已具备的能力描述为残缺，会把读者推回手工 CPS/memo-proc 绕道，与"标准库最小原语集"的 ADR-041 决策目的相悖。
- **建议处置**：按 AR-05 纪律对 sicp-guide 做一次"修后重跑 + 改写"（重放脚本已在 `plan/history/sicp-audit-programs` 与上轮执行记录中现成）：§2.4 改为"call-cc 全位置可用（continuation_contract 形态矩阵钉住）"，保留 CPS 一节作为教学路径而非"实用规则"；§2 对照表与 §5.5 边界清单更新为"标准库已提供 ADR-041 三组原语"；§2.2/2.3/2.5 标注"教学演示绕道，生产请用 stdlib"。工作量 S，零风险。

### D-2 loop 多表达式 body：VM 编译路径接受，stage-0/元循环路径拒绝（三面语义分叉）

- **严重级**：P2（权威执行面与语言合同冲突）
- **证据**：
  - 编译路径：`langs/core/assets/compiler/compiler.zio:183-196`（zc-let）对 `mode 'loop` 只检查 `(> (count args) 1)`（"let/loop requires bindings and body"），随后 `zc-sequence` 把余下全部 form 当 do 编进尾位置——`(loop [i 0] (println i) i)` 在 VM 面正常执行。
  - stage-0：`langs/core/src/special/letloop.rs:96-102` 明确拒绝："loop body must be a single expression (use do for multiple)"。
  - 元循环：`langs/core/assets/interpreter/evaluator.zio:732` 同款类型化拒绝。
  - 语言合同：`book/language-reference.md:115`"body 要求单个表达式，多表达式使用 do"；`book/syntax-reference.md:113` 同。
  - 合同缺口：`grep "loop body" langs/core/tests/*.rs` 无一用例钉编译路径行为。
- **SICP 原理依据**：4.1.5——解释器与被解释（编译）语言必须同一语义；`docs/eval-pipeline.md:36`"同一个目标程序从源码、预编译制品或交互入口进入后，运行期含义一致"被此分叉违反：同一源码在 AST 面（bootstrap、教学元循环）与 VM 面可观察行为不同。
- **建议处置**：compiler.zio zc-let 的 loop 分支补 `(= (count args) 2)` 检查（一行，错误文本与两面对齐）；在 toolchain_contract 或新合同加"多 form loop body 在编译路径类型化拒绝"用例红→绿；`self-build --verify` 复核固定点。工作量 S，风险低（收紧而非放宽）。

### D-3 元循环面对 apply/sort 的拦截语义落后于 native 合同（4.1.4 原语表漂移）

- **严重级**：P3（仅元循环/教学面，Experimental）
- **证据**：
  - `langs/core/assets/interpreter/evaluator.zio:806-812`（zi-e-native 的 "apply" 分支）：`(>= (count args) 1) (<= (count args) 2)`，越界报 `:range-arity [1 2]`；而 ADR-036（docs/adrs.md:996）与 native（`langs/core/src/builtins/collections.rs:609` 起）规定 `(apply f arg1 ... args-coll)` 混插合法。即 `(apply + 1 [2 3])` 在 VM 面 = 6，元面 = arity 错误。
  - `evaluator.zio:402-409`（zi-e-sort）：`(zi-e-arity s 2 (count args))`，恰 2 参；native sort 支持单参默认 `<` 升序（collections.rs sort_fn、ADR-036:997）。即 `(sort [3 1 2])` VM 面正常、元面 arity 错误。
  - 比较器调用约定两面一致（native 同样传 [后项, 前项]、truthy=交换，collections.rs sort_fn 实现 vs evaluator.zio zi-e-sort-next），稳定性均成立——该维度无漂移。
  - `langs/core/tests/meta_interpreter_contract.rs` 现有 17 用例仅覆盖 1-2 参 apply（:163、:275、:500-502），未覆盖混插 apply 与单参 sort。
- **SICP 原理依据**：4.1.4——元循环求值器的"底层原语表"应以被解释语言的实际原语为准；原语表漂移使 S6/S7 教学程序在两个面下得出不同结果，且 eval-pipeline.md:3"不是与 VM 并列的生产语义权威"的豁免不能掩盖"同一程序两面不同行为"这一教学混乱。
- **建议处置**：优先方案——zi-e-native 的 map/filter/reduce/sort/apply 拦截仅在 callable 为目标语言闭包时生效，其余值委托 `zi-e-host-call` 交回 native（消除语义复写）；或最小方案——按 ADR-035/036 补齐元面 arity。合同补 2 用例（混插 apply、单参 sort 过元面）。工作量 S-M，风险低。

### D-4 局部 defmacro 两面行为不同且无文档

- **严重级**：P3
- **证据**：`langs/core/assets/compiler/compiler.zio:245`：`(zc-check s (= (count (get s :env)) 0) "local macro declarations require explicit top-level bindings")`——编译路径对非顶层 defmacro 类型化拒绝；`langs/core/assets/interpreter/evaluator.zio:697-712` 与 `langs/core/src/special/mod.rs:83`（bindings::do_defmacro）在任意环境允许 defmacro 建宏绑定。`book/language-reference.md:119-143`（宏节）与 `book/syntax-reference.md:136-141` 均未记载"仅顶层"边界。
- **SICP 原理依据**：同 D-2（4.1.5 语义一致）；宏作为元语言抽象的第一扩展点，其定义位置规则属于语言合同，不能靠"哪条路径跑"决定。
- **建议处置**：二选一并记录——(a) 文档标注边界（AR-05 风格，一句话进两书宏节）；(b) 放宽编译路径与两面统一（需评估宏安装到 compiler_env 的时机）。推荐 (a)，工作量 S。

### D-5 相等语义四谓词无统一合同章节（book 层缺口）

- **严重级**：P3（文档缺口，影响程序可读性与教学）
- **证据**：
  - 原语存在：`langs/core/src/builtins/predicates.rs:453-462`（eq?/eqv?/equal?）与 `langs/core/src/builtins/numeric.rs:771`（=），语义分别锚定身份（:318 注释）、身份+跨宽度精确数值（ADR-028 细则）、深结构相等（:323-325）。
  - 未文档化的关键行为：`numeric.rs` `eq`（=）对非数值对走 `first != other` 结构比较——即 `(= [1 2] [1 2])`、`(= :a :a)`、`(= "x" "x")` 为 true 而 `(= 1 1.0)` 为 false；此可观察语义在 `book/language-reference.md` 与 `book/syntax-reference.md` 均无记载（book 全文仅在包身份语境提 eqv?，language-reference.md:189）。
  - `docs/language-map.md:27` 的合同行"区分身份、数值等价与结构相等；相等与 hash 一致"在 book 层无对应落点。
- **SICP 原理依据**：2.3.1——quote 与 eq?/equal? 是符号数据抽象的基础谓词；S2/S3/S6 各检验程序直接依赖 eq?/equal? 的区分，教材读者在 zio 找不到权威定义处。
- **建议处置**：language-reference 增"相等与身份"小节：四谓词表 + "'=' 非数值时结构比较"显式条目 + cell/package/continuation 按堆单元身份的既有裁决汇总。工作量 S。

### D-6 pipeline.zio 对未知阶段报错时点自相矛盾（文档内部矛盾）

- **严重级**：P3
- **证据**：`libs/std/pipeline.zio:8`（头注释）"Unknown stages raise an error at expansion time"；同文件 doc 注释（:24-27）"未知阶段或非 count 的聚合展开为 (error ...) 调用，在运行时报错"；实现为后者（:31-37 生成 `(error ...)` 调用）。`plan/feature-matrix.md:130` 亦写 "expansion errors for unknown stages"。宏的报错阶段（expand 期 vs 运行期）恰是元语言抽象合同的一部分，两头说法会让 DSL 用户对错误时点形成错误预期。
- **SICP 原理依据**：第 4 章——宏展开是独立阶段，"何时失败"是展开器合同的一部分（eval-pipeline.md"展开"行亦要求阶段授权与约束明确）。
- **建议处置**：统一为"运行期报错；compile-time ExpandError 为 Planned"（与 feature-matrix 的 Planned 标注一致），改头注释一行。工作量 S。

---

## §3 机会清单（Opportunities）

### O-1 stdlib 通用序列操作改走 ZOS 泛型派发（数据导向的可加性自食其力）

- **性质**：SICP 2.4.2/2.4.3 的核心主张——cond 类型分派不可加，表格/泛型派发可加。
- **证据**：`libs/std/persistent.zio:9-24`（conj/pop/peek 以 `(vector? ...)`/`(map? ...)`/`(list? ...)` cond 链分派）、`langs/core/assets/std/core.zio:164-190`（first/rest/last/nth 同款）、`:275-285`（into）。语言面已具备可加机制：ZOS 把内建值映射为隐式类（`langs/core/src/zos/apply.rs:160-183`），defgeneric/defmethod + extend-type 可为 Vector/List/Map/Stream 各自安装方法而无需改旧函数体。
- **收益**：新增序列类型（如 stream、buffer、未来惰性序列）以 extend-type 加入，不动 core.zio/persistent.zio；同时让 protocol.zio 获得真实使用面（当前仅测试使用，`langs/cli/tests/libs/protocol.zio`）。
- **工作量**：M（多函数迁移 + 行为等价合同盯防）；**风险**：低（语义等价重写，cond 保留为方法体实现细节）。

### O-2 put/get 操作表原语一等化（数据导向编程的最后一块脚手架）

- **性质**：SICP 3.3.3 的全局表格是数据导向派发的教材载体；sicp-guide §2.5 已实证"嵌套映射 + set! 全局变量"绕道。
- **证据**：`book/sicp-guide.md:192-219`；ADR-041（docs/adrs.md:1129）已确立"把实证绕道一等化进 stdlib"的先例与纪律（.zio 实现、零 native、受控边界）。
- **建议**：stdlib 提供 `make-table`/`table-put!`/`table-get`（或二维表 `define-table`），实现为闭包 cell（复用 ADR-041 的 cell 手法），避免全局 `*op-table*` + set! 模式。
- **工作量**：S；**风险**：低（与 cell 同一受控补口子模式，不引入新 Value 变体）。

### O-3 stream 与通用序列库的误用边界文档化 + `stream?` 谓词

- **性质**：ADR-041 流表示（二元正规表 `[head memo-thunk]`）的闭包性质收口。
- **证据**：`langs/core/assets/std/core.zio:673-683`——流是普通表，`(rest s)` 返回 `(list thunk)`（单元素表，含 thunk）而非强制后的尾流；`first`/`take`/`into` 等通用操作对流的静默误用无合同标注。ADR-041 约束节（docs/adrs.md:1163）只写了"stream 基元组不做序列范式组合子"，未写"通用序列操作对流的行为未定义"。
- **建议**：ADR-041 代价节与 book 补一条边界 + 提供 `stream?`（按 `[head thunk]` 形状判定，函数值头表即流）供用户分支。
- **工作量**：S；**风险**：低。

### O-4 S7 amb 从 CPS 改写为 call-cc 版（兑现 SICP 4.3 原版教学路径）

- **性质**：call-cc 修复（db9c459）后，教材原版的 `amb`（基于底层续体跳转）在 zio 上已可直写，不必再绕显式 CPS。
- **证据**：`book/sicp-guide.md:151-188`（§2.4 原文明确"amb 与回溯一律用 CPS"的理由已失效）；`langs/core/tests/continuation_contract.rs:269-434` 形态矩阵已钉住全位置语义。
- **建议**：sicp-guide 重写（并入 D-1 处置）时给 S7 增加 call-cc 版 amb（或以 `examples/` 提供），保留 CPS 版作为 4.3.3 分析式求值器的对照。
- **工作量**：S；**风险**：低（教学代码，重放脚本验证）。

### O-5 用户级动态绑定原语或 ADR-023 措辞降级

- **性质**：SICP 第 3 章模块化策略中"动态范围"的原语缺口。
- **证据**：ADR-023（docs/adrs.md:545）"动态绑定以及 condition／handler／restart 的有效范围须与续体转移一致定义"；eval-pipeline.md:50 同样假设存在"动态绑定"。但全仓 grep（`parameterize|dynamic-bind|with-bindings|fluid`）无任何用户可用的动态绑定原语——唯一动态上下文是 `in-package`（ADR-024 细则 3，每上下文状态，非语言级动态作用域绑定）。合同引用了一个不存在的语言面。
- **建议**：二选一：(a) 以 dynamic-wind + 已有动态帧机制提案一个最小 `with-dynamic-bindings`（参数化风格），与续体/暂停语义（ADR-032"动态范围原样保留"）共同定义；(b) 把 ADR-023/eval-pipeline 中的"动态绑定"措辞降级为"condition/handler/restart 动态范围"。推荐 (b) 先行（零实现成本），(a) 进 WP 路线。
- **工作量**：决策 S，实现 M；**风险**：低（文档）/中（新动态帧种类需与续体快照、暂停快照、recur 展开合同交互，compiler.zio:197-219 的 zc-recur 已按 `:dyn` 帧栈计数展开，新增帧种类触及该机制）。

### O-6 `'()` 与 nil 二元性的正式裁决

- **性质**：闭包性质的已知收窄点的设计收口（非缺陷——sicp-guide §2.1 已实证文档化）。
- **证据**：`book/sicp-guide.md:48-65`（`'(())` 是列表值非 nil；`(eq? '() nil)` false；计算耗尽的表以 nil 结尾）；`book/language-reference.md:9`"'() 是列表值，不等同于 nil"；zio reader 把 `()` 读作求值为 nil 的空形式、`'()` 读作空列表值。
- **建议**：以一条细则正式钉住"两种空"的完整合同（打印、相等、真值、`count`、与 datalog/entity 等库的交界），把"当前词法边界"升格为明确决定或给出统一路线。只做决策文档；若统一表示则属全链变更（L），不建议现在做。
- **工作量**：决策 S；**风险**：低。

---

## §4 重构建议排序

### 立即做（S 级，随下一批次顺手收口）

1. **D-1** sicp-guide 修后重跑与改写（含 O-4 的 call-cc 版 amb）——文档失实直接误导教学主路径，且重放工具链现成。
2. **D-2** compiler.zio loop 单表达式检查 + 合同用例——一行收紧，消除权威面与合同的冲突。
3. **D-6** pipeline.zio 报错时点注释统一——一行。
4. **D-5** language-reference 相等小节——四谓词一张表。
5. **D-4** 局部 defmacro 边界文档标注（或统一，先文档）。

### 进 WP 路线（需独立切片/ADR）

6. **D-3** 元面 HOF 拦截改为"仅目标闭包拦截、其余委托 native"——放 meta 工具链或 AR 系列，配 2 个合同用例。
7. **O-1** stdlib 通用操作协议化——建议作为 WP-08 后的新切片，ADR 先钉"行为等价 + cond 为实现细节"边界。
8. **O-2** 操作表原语——沿用 ADR-041 切片模式（细则 → 合同红→绿 → self-build 固定点）。
9. **O-5** 动态绑定——先做措辞降级（可随 D 批次），实现提案进 WP 路线，须与续体/暂停/recur 动态帧合同共同评审。
10. **O-3、O-6** 文档级收口，可挂在相应 ADR 的下一次维护。

### 明确不做（含理由）

- **点对/可变 pair/通用惰性序列类型**：上轮 SICP 完备性审核已实证为设计选择，ADR-041 以受控原语集（range-list/cell/stream）收口绕道成本；引入 pair 需动 Value 表示并与 ADR-038/040 性能路线预留冲突，收益不成立。
- **元循环面实现 call-cc/dynamic-wind**：违背 ADR-021 单一权威执行面纪律；现状（类型化拒绝 + 文档指引走 VM 面或 CPS）是正确边界，只需按 D-1 更新表述。
- **用户可扩展 reader 标签（tagged literal）**：ADR-034/037 已明确不做；SICP 同像性所需的表达力已由宏 + `read-string` 覆盖。
- **`/` 有理化、机器整数自动提升、decimal**：ADR-028 未批准清单维持；整数溢出类型化拒绝 + bigint 传染已是自洽合同。
- **为 SICP 教学单独加特殊形式**（如 `amb` 内置）：S7 已证明 CPS/call-cc 路线可表达；特殊形式集应保持收敛（language-map.md:23 的既有约束）。

---

## 附：本次审核确认的一致性事实（防止未来误报）

- `let` 顺序绑定三面一致：`langs/core/src/special/letloop.rs:13-34`（do_let/do_let_star 均传 sequential=true，:60-71 的 parallel 分支是死代码）、`evaluator.zio:721-727`、`compiler.zio:183-196`；`book/language-reference.md:79` 与文档一致。
- 特殊形式集三面对齐：`langs/core/src/special/mod.rs:65-114` 与 `evaluator.zio:684-747` 逐项对得上；call-cc/dynamic-wind 在 stage-0/meta 面均为类型化拒绝（mod.rs:109-114），与 ADR-021 及 book/language-reference.md:234"不提供第二套语义"一致。
- 宏展开单源：compiler.zio zc-expand → zi-expand（同一 expander），宏体自由名定义处环境解析已由 WP-07 细则 3 钉合同。
- 数值塔：bigint 已进值表示（ADR-028 细则修订），`= / eqv?` 跨宽度精确；编译器常量编码 `zc-const-tag` 对 bigint/char 的顺序与合同（compiler.zio:67-84）与 ADR-033 一致。
- ZOS 内建隐式类映射完备（apply.rs:160-183，覆盖全部 Value 变体），多参分派可加性机制成立。


# Part 2 · 代码实现审核

---

# zio 实现层 SICP 思想审核（代码实现，2026-11-10）

审核对象：`langs/core/`（66 个 .rs，30,673 行）+ `langs/core/assets/`（自宿主 2,948 行）+ `langs/core/tests/`（26 文件，559 个 `#[test]`：tests/ 374 + src 内嵌 185）。基线：dev @ 7d109a0，**工作区含未提交改动**（context.rs / eval.rs / observer.rs / vm/engine.rs，git diff +285/−121 于 engine.rs）。方法：只读，通读引擎与求值器全部代码，与 `docs/zio-architecture.md`、`book/`、`plan/audit-remediation.md`（AR-01~08 执行记录，AR-09 记录缺失）及上轮审核 `plan/history/2026-11-09-sicp-completeness-audit.md` 对照。未跑测试、未构建。

## §1 总评

1. 这是一份把 SICP 4.1/5.2 思想落到实处的实现：AST 求值器（eval.rs，带尾位置跟踪的 trampoline）与显式控制求值器（vm/engine.rs，堆上帧链 + pc 派发）分离清楚，且按 ADR-021 把两者定位为"stage-0 机制 vs 唯一语义权威"，边界有合同（self_hosting.rs 的 NoInterpretedFrontend 防回退探针）。
2. 特殊形式派发是单一可枚举表（special/mod.rs:65-117，37 名，`is_special_form_name` 从同一表派生，杜绝"可跳过实参收集"谓词与派发器漂移）——数据导向精神的正面样板。
3. 编译器唯一来源在自宿主 compiler.zio，Rust 侧只做 wire 表驱动解码（wire.rs 45 个 serde rename ↔ Instruction 45 变体 ↔ compiler.zio emit），运行时不含第二份编译语义；环境变异（set/def/imports）唯一实现在 env.rs，自宿主 evaluator 经 `interpreter/env` native 委托同一份代码——双面漂移面被结构性压到最小。
4. TCO 是真实现：TailCall 在帧内重绑 locals 不压帧（engine.rs:1087-1103），尾调用丢弃动态作用域有类型化守卫（981-991）；multi-shot call/cc 快照整个帧链 + 动态链，run_token 绑定属主 run，dynamic-wind 公共前缀测试区分"放弃/重入/保持"三种 extent（1695-1723、1977-2029），实现质量高于一般生产 Lisp。
5. ADR-039 全局调用点缓存（生成代数校验 + 直接映射 128 桶 + 证据路径）与 ADR-040 Value≤32B 的 const 断言（value.rs:367-370）表明表示层优化有钉死机制，不是口头承诺。
6. 主要问题集中在两处：一是**工作区里有一份未完成、不可编译的 AR-09 重构**（Outcome 迁移只改了 Call/TailCall 臂，`pending_module` 未声明就使用）——这与上轮审核对 AR-06 中间态的纪律提醒同型复发；二是 run_loop 已膨胀为 1,324 行单函数、44 指令臂、错误 unwind 嵌套 14 层，指令语义表与机器循环、观测、条件系统纠缠在同一作用域，SICP 5.2 意义上的"控制器/指令表"分离在此失守。
7. 双面语义一致性总体良好：35 个共有特殊形式逐名核对一致（含 loop 单体 body、defmacro syntax-rules 最小 arity、let 顺序求值、set! 缺名创建绑定）；唯一实质漂移是 call-cc/dynamic-wind 在自宿主 evaluator 完全缺席（见 S-1）。
8. 测试是"合同"而非"用例集合"：24 个 `*_contract.rs` 各自头注引用合同章节、每测试钉一个可观察量；stdlib_surface 的"存在+语义+类型化拒绝"三件套成模板。但 src 内嵌单测里有三份逐字拷贝的迷你 reader（约 530 行），其词法口径（无 char/bigint/hex/`#` dispatch）落后生产 lexer，控制着特殊形式模块的单测输入面。
9. 错误处理一致性达标：22 个 EvalError 变体全部携带 SpanContext，AST 侧 eval_inner 统一 `with_fallback_span`（eval.rs:293）、VM 侧 attach_instruction_span 统一补 span（engine.rs:2278-2322），"错误类别、载荷、source name/span、先前输出"四项观察（book/language-reference.md:225）在结构上有支撑。
10. 综合判定：语义核心达到或超出 SICP 对生产级 Scheme 的构造要求；需要处理的是工程卫生（工作区纪律、巨型函数、测试重复、死代码）而非语义偏差。

## §2 缺陷/坏味清单

编号 I-n。P0=阻断/损坏，P1=高危，P2=应排期，P3=卫生项。

---

**I-1 · P1 · 工作区含不可编译的 AR-09 半途重构（工作区完整性）**

- 证据：
  - `src/vm/engine.rs:624-645` 新增 `enum Outcome<'a>{Continue,Return,Call,Tail}`，派发闭包签名改为 `|| -> Result<Outcome<'a>, EvalError>`（engine.rs:803）；
  - 但只有 Call/TailCall 臂迁移完成（1014/1017 `Ok(Outcome::Return/Continue)`、1101 `Ok(Outcome::Tail)`、1129 `Ok(Outcome::Call)`），其余指令臂仍是旧协议：`Instruction::Return` 返回 `Ok(Some(value))`（engine.rs:1233），闭包结尾 `Ok(None)`（1615），尾调用 native 兜底 `call_value(...).map(Some)`（1154）；
  - 循环侧消费仍是 `match result { Ok(Some(value)) => …, Ok(None) => … }`（engine.rs:1626-1644），与 Outcome 类型不匹配；
  - `pending_module.take()`（engine.rs:1621）在全文件仅此一处出现，**变量从未声明**。
  - 配套改动（context.rs/eval.rs/observer.rs 的 `tick()`/`pause_due()`）本身自洽；断裂只在 engine.rs 循环收尾。
- 结论：当前工作树 `langs/core` 无法通过 `cargo check`。audit-remediation.md 执行记录止于 AR-06（105-116 行）与 AR-02~05（118-124 行），**无 AR-07/08/09 记录**，而 HEAD 已含 AR-07/08 提交（d75327b/6f16b3d）——执行记录文档落后于仓库；AR-09 是进行中的未提交改动。
- SICP/工程依据：解释器是"活的控制器"；不可编译的工作树使任何行为探针、合同验证、上轮审核式 worktree 对照全部失效。上轮审核 §5 已就 AR-06 中间态提出同一纪律问题（`plan/history/2026-11-09-sicp-completeness-audit.md:119`），本轮复发。
- 建议（行为保持）：完成迁移而非回滚——Return 臂改 `Ok(Outcome::Return(value))`、`Ok(None)`→`Ok(Outcome::Continue)`、循环侧补 `Ok(Outcome::Call/Tail)` 处理并声明 `pending_module: Option<Arc<ModuleArtifact>>`（Tail 臂写入它）；验收 = `cargo test -p zio-core` 全绿 + Criterion 主锚点对照（AR-09 合同）+ 更新 audit-remediation.md 执行记录（补 AR-07/08/09 三条）。
- 涉及文件：`src/vm/engine.rs`、`src/context.rs`、`src/eval.rs`、`src/observer.rs`、`plan/audit-remediation.md`。看护合同：continuation_contract、pause_resume_contract、vm_condition_contract、dynamic_wind_contract、bounded_execution。

---

**I-2 · P2 · run_loop 巨型函数：指令表与机器循环未分离**

- 证据：`src/vm/engine.rs:647-1970`，函数体 1,324 行；主 match 44 个 `Instruction::` 臂（851-1614）；错误 unwind 段（1649-1966）最大嵌套 14 层；单臂内再嵌套完整子系统（Call 臂内联观测报告 46 行，1035-1080；FindRestart 臂内联闭包构造 32 行，1540-1570）。
- SICP/工程依据：SICP 5.2 的显式控制求值器把"控制器代码"（指令序列）与"每条指令的语义动作"分开陈述；本实现把取指、fuel/pause 检查点、帧切换、动态链、两套错误边界、观测、教学追踪全部放进一个闭包作用域，改动任何一条指令语义都要在 1,300 行内定位，review 与合同定位成本高。
- 建议（行为保持，分两片）：
  1. 先提取无副作用边界的纯 helper：`Instruction::Call` 臂的观测块 → `report_compiled_call(observation, …)`；`FindRestart`/`Signal` 的符号提取 → `symbol_operand(value) -> Result<String>`（同一模式在 1318-1323、1482-1487、1502-1507、1522-1527 重复 4 次）。
  2. 再按指令族拆分执行函数（`exec_stack_ops` / `exec_call` / `exec_dynamic` / `exec_condition`），共享一个 `RunState<'a>` 结构（module/fn_index/locals/env/stack/handlers/error_envs/pc/calls/dyn_frames），保持 fault_pc 语义与 `Outcome` 返回协议不变。
- 涉及文件：`src/vm/engine.rs`。看护合同：全量 + Criterion 对照（取指路径是性能锚点，须逐锚点前后相等或改善）。

---

**I-3 · P2 · 两套错误边界系统并存且 cleanup 逻辑重复**

- 证据：
  - legacy try/catch：`HandlerFrame`（engine.rs:81-91）+ `Handler/Unhandler/ClearError` 指令（1292-1308），目标为 pc 跳转表；
  - 条件系统：`DynFrame::WithHandlers/RestartCase/UnwindProtect/Wind`（307-340）；
  - 两系统交联靠 `dyn_boundary`（HandlerFrame:90）与 unwind 时 `inner` 判定（1688-1694）——"legacy catch 是最内层边界则不弹动态帧"的三态推理集中在一处，无独立合同名；
  - cleanup 执行代码重复两份：`Instruction::EndUnwindProtect`（1404-1427）与 `DynStep::RunCleanup`（1783-1815），均为"逐个 make_function_value + call_value + 首错保留"；
  - `WithCleanupError` 合成块重复两份（1804-1814、1819-1829）。
- SICP/工程依据：SICP 4.1 把动态 extent（dynamic-wind）视为求值器的一等结构；这里动态 extent 有两个物化层（pc 表 vs 值链），交集逻辑是全文件最脆弱的区域。重复块意味着"cleanup 失败合并规则"若改动需同步两处，contract §5 只能事后兜底。
- 建议（行为保持）：提取 `fn run_cleanup_fns(module, fns, locals, env, engine) -> Option<EvalError>` 与 `fn combine_cleanup_failure(cause, cleanup) -> EvalError`，两处调用同一实现；中期（标注为语义级、非本轮）评估 `try` 编译到条件系统而不是 Handler 表，删除交联逻辑——需 ADR 与红→绿合同先行。
- 涉及文件：`src/vm/engine.rs`。看护合同：vm_condition_contract（§4/§5 全部）、condition_restart_contract、dynamic_wind_contract。

---

**I-4 · P2 · 测试用迷你 reader 三份拷贝，词法口径落后生产 lexer**

- 证据：`src/eval.rs:671-869`（test_tokenize/test_read_tokens/test_parse_atom，约 215 行）、`src/special/control.rs:164-321`（约 158 行，注释自认 "duplicates test_parse_atom from eval tests"）、`src/special/letloop.rs:160-317`（约 158 行）。合计约 530 行。
- 缺陷实质：三份拷贝互有微漂移（control.rs/letloop.rs 版本丢 "`" | "~" | "~@"` 分支），且都无 char/bigint/`0x`/`#` dispatch——这些模块的单测在"另一个方言"上验证。若有人依 eval.rs 版本"修复"另两份，或三份各自漂移，特殊形式单测口径将不可信。
- SICP/工程依据：SICP 4.1.4 强调 reader 是元语言抽象的共享底座；测试里的方言漂移正是"语义重复导致漂移"的教科书形态。
- 建议（行为保持）：提取 `#[cfg(test)] pub(crate) mod test_reader`（src/test_reader.rs 或 src/testing/），一处实现三处引用；或直接改用 `crate::reader::read_program_with_source`（真实 reader），由 lexer_literal_contract 已有的词法合同护住差异。
- 涉及文件：`src/eval.rs`、`src/special/control.rs`、`src/special/letloop.rs`、新增测试工具模块。看护合同：无语义变化；验收为既有单测全绿。

---

**I-5 · P3 · 死代码三处**

- 证据：
  1. `src/special/letloop.rs:36-71`：`do_let_inner` 的 `sequential: bool` 参数恒为 true（调用点 24/33 都传 true），`else` 平行 let 分支（60-71）不可达；
  2. `src/env.rs:340-344`：`ZIO_PROBE_ARITY` 环境变量门控的 `eprintln!` 调试钩子留在 `Env::bind`（库代码里）；`std::env::var_os` 在每次 arity 错误路径执行；
  3. `src/vm/loader.rs:122`：bootstrap 名称收集 `matches!` 含 `"defmacro-rules"`——全仓（src+assets+libs）没有任何 `defmacro-rules` 形式；真实机制是 `defmacro` + `syntax-rules` body（bindings.rs:129）编译为 `:macro-rules` 指令（compiler.zio:244）。死名字误导读者以为存在该形式。
- 建议：删除 letloop 死分支与参数、删除 ZIO_PROBE_ARITY 钩子（或移到 debug_assertions）、loader.rs 去掉 `defmacro-rules` 字面量。均为行为保持。
- 涉及文件：`src/special/letloop.rs`、`src/env.rs`、`src/vm/loader.rs`。看护合同：special/letloop 单测、bootstrap 相关 self_hosting。

---

**I-6 · P3 · 结构性重复（打印/Display）**

- 证据：`src/value.rs:733-801`：`pretty_print` 的 List 与 Vector 分支除括号字符外逐行相同（is_short 判定 + 循环 + 换行缩进，两份各 34 行）；`src/error.rs:239-340+`：`EvalError::Display` 22 个变体每臂手写 `"…{}"` + `ctx.location()` 拼接，无统一后缀 helper。
- 建议：pretty_print 提取 `fn pretty_seq(f, items, open, close, indent)`；Display 提取 `fn with_loc(f, head: fmt::Arguments, ctx)` 或宏。行为保持（输出逐字节不变，用 fmt.rs 既有 13 个打印测试 + reader_dispatch 合同的 span 输出断言护住）。
- 涉及文件：`src/value.rs`、`src/error.rs`。

---

**I-7 · P3 · engine 身份用裸指针 usize，模式重复且脆弱**

- 证据：`src/vm/engine.rs:674` `let engine_identity = engine as *const dyn EvalEngine as *const u8 as usize;`（dyn trait object 指针身份：vtable+data 双指针胖指针，cast 到 `*const u8` 只保留 data 指针）；同型表达式在 `FindRestart` 闭包内重复（1544-1551）。依赖"同一 engine 的 `&dyn` 视图 data 指针相同"——成立但依赖未写进注释的胖指针细节，且两处手写便于复制扩散。
- 建议：提取 `fn engine_identity(engine: &dyn EvalEngine) -> usize` 一处实现 + 注明"trait object data 指针即上下文身份，上下文不移动"；行为保持。
- 涉及文件：`src/vm/engine.rs`。看护合同：pause_resume_contract（跨 run 链属主切换）。

---

**I-8 · P3 · 特殊形式名遮蔽规则未成文**

- 证据：`src/eval.rs:374-383`：head 为特殊形式名时先走 `eval_special_form`，宏展开在其后——用户 `(defmacro let …)` 在所有面都会被特殊形式拦截，永不生效；compiler.zio 同序。`book/language-reference.md:73` 只对 `and`/`or` 记录了"特殊形式优先于同名函数"，未声明一般规则（37 个保留名的完整清单也不在书中）。
- 建议：不改代码；在 syntax-reference 增"保留名"节（列出 special/mod.rs 的 37 名 + `is_special_form_name` 的单一来源说明），或加一条合同测试把"37 名 defmacro 均被拦截"钉住。行为保持。
- 涉及文件：`book/syntax-reference.md`、可选 `tests/reader_dispatch_contract.rs` 或新合同。

---

**正面记录（不占编号）**：特殊形式单表派发（mod.rs:65）；wire 45 opcode serde 表驱动；`Value` ≤32B const 断言（value.rs:367）；`Env` 有界 Debug 防环（env.rs:81-111）；ADR-039 缓存"静默回退，不因缓存报错"（engine.rs:2439-2485）；CallCC 捕获点"栈形即恢复点所见"注释及实现（1158-1196，上轮 P1 的修复证据）；harness 运行边界取消/超时/暂停优先级阶梯（harness.rs:398-409）；bootstrap fail-closed 与 ModuleRoots 显式授权（bootstrap.rs:21-31）。

## §3 双面漂移清单（Rust 侧 vs assets/ 自宿主）

**S-1 · call-cc / dynamic-wind 在自宿主 evaluator 缺席，错误形态两面不同**
- Rust AST 面：special/mod.rs:109-114 类型化拒绝 "call-cc requires the instruction VM (ADR-021)…"。
- 自宿主面：evaluator.zio 的 `zi-e-special`（684-747）与 `zi-e-condition-special`（288-338）都没有这两个名字——元解释器（zi-eval）里 `(call-cc …)` 退化为普通符号调用，报 symbol-not-found 类错误（interpreter.rs:660-663 的 `interpreter/env :get`），消息与错误类别均与 ADR-021 合同不一致。
- 影响：元循环求值器是 S6 检验的官方表面；同一程序两面错误口径不同违反"两面行为逐合同相等"的既定口径（AR-01 P3 曾以"Rust/自宿双面 span 逐字节相等"为验收标准）。低危（两面均为 stage-0 机制，用户主路径是 VM），但应补齐：在 zi-e-special 加与 Rust 同文案的 `:invalid-form` 拒绝（约 4 行）。
- 看护合同：meta_interpreter_contract（补一条 call-cc/dynamic-wind 拒绝形态探针）。

**S-2 · 特殊形式集合：Rust 37 名 vs 自宿主 35 名**
- 逐名核对：quote/quasiquote/unquote/unquote-splicing/def/set!/defn/fn/defmacro/if/do/and/or/cond/let/let*/loop/recur/try/module/export/require/defclass/defgeneric/defmethod/call-next-method/defpackage/with-handlers/restart-case/invoke-restart/find-restart/unwind-protect/condition?/signal-condition!/error! 两面齐备且语义参数一致（let 顺序求值、loop 单体 body 约束 evaluator.zio:732 ↔ letloop.rs:99-101、defmacro min-2/syntax-rules 分流 bindings.rs:115-141 ↔ evaluator.zio:698-707、set! 缺名创建绑定 data.rs:164-166 ↔ interpreter.rs:684-690）。差集恰为 S-1 的两个名字。
- 结论：除 S-1 外无集合漂移；建议把"35+2 逐名对照"固化为一份合同测试（query service 已能枚举特殊形式面，stdlib_surface 三件套模式可复用）。

**S-3 · 环境变异唯一实现（结构性防漂移，正面）**
- 自宿主 evaluator 的 `interpreter/env :set/:update`（evaluator.zio:79,87,448,451,711）全部委托 Rust `Env::set/set_global`（interpreter.rs:684-691），元解释器不持有第二份绑定语义。这是双面漂移控制的最强结构保障，应在 docs/eval-pipeline.md 明示为设计不变量。

**S-4 · 编译器/解码器三方一致性靠字符串与合同，无编译期互检**
- compiler.zio emit 的 wire 名 ↔ wire.rs 45 个 serde rename ↔ Instruction 45 变体：新增 opcode 若漏 rename，decode 错误由 serde 默认报（错误信息可定位），自宿主固定点（self_hosting.rs stage0/1/2 相等）会先红。可接受，但三方一致性目前只有 self_hosting + compiled_literal_contract + vm_loader_contract 三层合同兜底；建议 wire.rs 对 rename 表与 Instruction 变体数做一次 `const` 断言或测试（行为保持，纯防护）。

**S-5 · reader 双面一致已合同化（正面）**
- ADR-034 dispatch 集合、ADR-037 数字/块注释、`a#b` 单 token：reader/reader.rs:196-326 与 reader.zio:123-292 行为对应，且 AR-01 记录"Rust/自宿双面 span 逐字节相等"有合同（reader_dispatch_contract.rs 10 用例）。未见新漂移。

**S-6 · 观测/教学事件双面分工有合同（正面）**
- 编译路径 callee 报告在 VM（engine.rs:1035-1079，"both ports report here now" 注释），AST 面报告非编译 callee（eval.rs:420-459），NoInterpretedFrontend（self_hosting.rs:13-31）防编译前端回退 stage-0。两面事件口径互斥有界。

## §4 重构分片建议（每片独立可提交、行为保持）

| # | 分片 | 内容 | 涉及文件 | 验收方式 | 风险与看护 |
|---|------|------|----------|----------|-----------|
| R1 | **收尾 AR-09 迁移** | 完成 Outcome 协议（Return/Continue 臂、循环侧 match、声明 pending_module），提交并补写 audit-remediation.md 的 AR-07/08/09 执行记录 | vm/engine.rs、context.rs、eval.rs、observer.rs、plan/audit-remediation.md | `cargo test -p zio-core` 全绿；Criterion 主锚点（sum_loop_unit/recursion_unit/macro_unit）前后对照不劣化；`self-build --verify` | 取指路径是全部性能锚点；看护 continuation/pause_resume/vm_condition/dynamic_wind/heap_lifecycle |
| R2 | **cleanup 去重** | 提取 `run_cleanup_fns` + `combine_cleanup_failure`，EndUnwindProtect 与 RunCleanup 共用 | vm/engine.rs | vm_condition_contract §5 全部 + dynamic_wind_contract 全绿 | 两处合并规则必须逐行为相等（首错保留、cleanup 失败不吞原错误） |
| R3 | **测试 reader 收敛** | 新增 `#[cfg(test)]` 共享 mini-reader 模块（或直用生产 reader），替换三份拷贝 | src/eval.rs、special/control.rs、special/letloop.rs、新增 src/testing.rs | 既有 src 单测全绿，无断言改动 | control/letloop 版本缺 `` ` ``/`~` 分支——合并后补这两分支的单测用例属于扩展，须另列 |
| R4 | **死代码清理** | 删 do_let_inner 死分支与 sequential 参数；删 ZIO_PROBE_ARITY 钩子；删 loader.rs `defmacro-rules` 死名 | special/letloop.rs、env.rs、vm/loader.rs | special 单测 + self_hosting 全绿 | `defmacro-rules` 若属外部约定需先 grep CLI/apps（已核：无引用） |
| R5 | **engine 观测/符号臂提取** | 提取 `report_compiled_call`、`report_return`、`symbol_operand`（4 处重复）、`engine_identity`（2 处） | vm/engine.rs | 全量合同 + Criterion（观测仅在 active 时执行，冷路径无影响） | fault_pc 与 TeachingCall 字段逐字段保持 |
| R6 | **run_loop 指令族拆分** | 引入 `RunState<'a>`，按指令族拆 exec 函数，Outcome 协议不变 | vm/engine.rs | 全量合同 + Criterion 全锚点对照 + bench.sh 冷窗口 | 最大的一片；建议在 R1 落地后、以 R5 的小提取热身为前导；fault_pc 语义（601/829）与 unwind 边界（dyn_base）逐点保持 |
| R7 | **打印/Display 去重** | pretty_seq helper；EvalError Display 位置后缀统一 | value.rs、error.rs | fmt.rs 13 打印测试 + reader_dispatch span 断言 | 输出逐字节不变 |
| R8 | **文档/合同补强** | syntax-reference 保留名节（I-8）；wire rename↔Instruction 变体数防护测试（S-4）；meta_interpreter 补 call-cc/dynamic-wind 拒绝形态探针（S-1 前置合同，红） | book/syntax-reference.md、vm/wire.rs 或 tests/、tests/meta_interpreter_contract.rs、assets/interpreter/evaluator.zio | S-1 合同红→绿（evaluator.zio 加 4 行拒绝） | S-1 是唯一语义改动片，独立提交并记录 ADR 引用 |

建议顺序：R1 → R2 → R4 → R3 → R5 → R7 → R6 → R8（R8 的合同部分可与 R1 同批，S-1 修复随 R8 收尾）。R1 是其它所有片的先决条件；R6 建议单独一个批次配 Criterion 前后对照，与性能整改纪律一致（audit-remediation.md 批次 3 口径）。


# Part 3 · 性能审核

---

# 性能审核报告（AR-09 后静态审核）

- 日期：2026-11-10
- 审核方式：纯静态（未构建、未跑 cargo、未跑 bench——主会话 Criterion 对照窗口期间执行）
- 工作区状态：`langs/core/src/vm/engine.rs`、`context.rs`、`eval.rs`、`observer.rs`、`plan/audit-remediation.md` 有未提交 AR-09 改动，本报告按当前文件状态分析
- 依据：plan/audit-remediation.md、plan/benchmarks.md、plan/history/2026-11-08-syntax-performance-audit.md §5、langs/core/benches/zio_bench.rs、docs/adrs.md（ADR-038/039/040/041）

---

## §1 当前性能台账

### 1.1 测量口径（两个互不混比的窗口）

| 工具 | 口径 | 用途 | 状态 |
| --- | --- | --- | --- |
| Criterion（`langs/core/benches/zio_bench.rs`） | 同机连续前后对照，release | AR-06→09 每步的裁决 | 26 项现役基准，按执行面前缀分组 |
| `tools/bench.sh` | 跨语言冷进程外部时间窗（WP-03） | 跨语言定位 | AR-06 后记录过一轮；AR-07/08/09 之后**缺复测记录** |

基准文件头注释钉住分组语义：`stage0_ast/` 是 stage-0 教学机器（非生产语义权威）、`vm_compile/`、`vm_execute_precompiled/`（热 VM，编译在计时环外）、`production_run_source/`（逐 form 生产入口）。冷热不混。

### 1.2 主锚点演化链（`vm_execute_precompiled/sum_loop_unit`，ns/迭代）

| 步骤 | revision | 数字 | 变化 | 可信度 |
| --- | --- | --- | --- | --- |
| 基线（AR-06 前） | 45e808c | 1365 | 13.646ms/10000 iter | 同机连续，可信 |
| AR-06 调用协议 | 6617dbd | 799 | −41.5% | 可信（两次污染窗口废弃重测） |
| AR-07 调用点缓存 | d75327b | 701 | −11.1% | 可信 |
| AR-08 Value 瘦身 | 6f16b3d | **589**（README 引用的主锚点） | −16.96% | 可信 |
| AR-09 取指瘦身 | 工作树（未提交） | **571**（612 → 5.706ms，−6.7%） | −6.7% | 可信（同机连续；ar08-head 复录 612 与 AR-08 的 589 有 ~4% 跨会话漂移，恰好说明"同机连续"纪律的必要性） |

审计观察：任务简报称"AR-09 数字稍后由主会话记录"，但工作树的 `plan/audit-remediation.md` 未提交 diff 中已含完整的 AR-09 完成记录（2026-11-10 · 批次 3 · AR-09——完成，含 −6.7% 与门禁）。本台账按 571ns 为当前主锚点；若主会话另有重测，以主会话数字为准。

辅助锚点（均有前后对照）：recursion_unit 1011µs→580→（AR-07 −15.1%）→（AR-08 −12.2%）→ 427µs（AR-09 −5.4%）；macro_unit 7.316→6.996µs（AR-06 −4.4%，Macro 走原路径符合预期）；编译轴 `vm_compile/sum_loop_unit` 3.880ms→（AR-08 −14.1%）；production_run_source/sum_loop_unit 17.824→11.379→8.500ms（AR-09 −5.0%）。

### 1.3 可信 / 缺记录清单

**可信（有逐数字对照）**：
- 主锚点全链（上表）；recursion/macro/编译/production 四轴；
- bench.sh 冷窗口（AR-06 后）：sum_10M 4833ms、fn_call_10M 6747ms、map_1000×1000 2450ms、fib_30 1501ms（518ns/调用）；
- AST 对照轴：countdown_10k 20.605→11.519ms、loop_10k 17.715→10.844ms（AR-06 连带，授权内）、fn_call 1255ns（AR-09 复测 1246ns，疑似回归已证伪为噪声）。

**缺记录**：
1. AR-07/08/09 之后 bench.sh 冷窗口**均无复测**——AR-08/09 的验收命令里写了 bench.sh 但执行记录只有 Criterion 数字；
2. 26 项基准中除四锚点外（defstruct/gf_dispatch/closure/map_over_15 等）无逐项数字台账，只有"27 项全部改善"汇总（且 criterion 目录存在 `cons_chain_100` 历史残留目录，非现役）；
3. benchmarks.md 规划的**集合与派发层**（GF 冷/热缓存、持久化更新）、**精确整数层**（位宽曲线）、**长会话/GC 暂停层**、**预算与取消层**全部"尚无新性能实测"（benchmarks.md:66）——heap_lifecycle 只有合同无基准数字；
4. AR-09 的"六处编译错误在制品收尾"细节只在计划文件，无独立提交可溯（revision 字段写"本分支首个提交"，尚未提交）。

### 1.4 §5.5 路线完成度

| §5.5 条目 | 状态 | 残余 |
| --- | --- | --- |
| 1 调用协议改造 | AR-06 ✓（−41.5%） | 闭包调用路径 + native 体自身工作（AR-06 记录自认）→ 见 PF-3/PF-7 |
| 2 调用点缓存 | AR-07 ✓（−11.1%） | 跨模块推测缓存、多态内联缓存 **ADR-039 明确不做** |
| 3 Value 瘦身 | AR-08 ✓（32B，const 断言钉死 value.rs:367-370） | **NaN-box 推迟**（ADR-040 约束行"不 NaN-box、不装箱小整数"） |
| 4 取指瘦身 | AR-09 ✓（−6.7%，工作树） | code/constants 仍是 `im::Vector`（RRB 树索引），见 PF-5——AR-09 的自然续章 |
| 5 JIT/ZIR | 未启动 | §5.5 明言"150–250ns 再往下需要 JIT" |
| 6 编译期成本轴 | 未动（WP-04 识别 reader 逐字符 + 每 form 固定开销） | 逐 form 仍 ~2–4ms 量级；PF-4/PF-10 属此轴 |

---

## §2 剩余热点分析（PF-1…）

逐迭代解剖（主锚点 sum_loop_unit，571ns/迭代，估 ~15 指令/迭代 ≈ 38ns/指令）：每迭代 = 3 条 Global 槽读（`<`/`+`/`inc`）+ 2 次 native 直通调用 + **1 次解释态 stdlib 函数调用（inc）** + 循环 rebind/跳转。以下按估计收益排序，全部为静态推理（标注"估计"）。

### PF-1 编译调用路径的无观测字符串克隆
- **证据**：`langs/core/src/vm/engine.rs:1037-1040` —— `let callee_name = target.name.clone().unwrap_or_else(...)` 在 `observation.is_active()` 检查**之前**无条件执行，每次非 native 编译调用克隆一次 `Option<String>`（malloc+free），即使无任何 observer。同函数 Return 路径（engine.rs:1211-1233）是先判 `is_active` 再构造载荷——Call 路径漏了同样的门。
- **估计**：~15-25ns/编译调用（malloc/free 对）。recursion_unit（500 次递归）与 fib 轴收益 ~3-5%；sum_loop 不受影响（其 Call 都是 native/inc）。
- **修复**：一行——把 clone 挪进 `is_active()`/`teaching_active()` 分支（teaching 分支自己也要用，取 `target.name.clone()` 在各分支内做）。

### PF-2 每指令 fuel 原子 RMW + tick 虚调用
- **证据**：engine.rs:815（`engine.tick()?` 每指令一次虚调用）→ context.rs:139-146（EvalContext::tick）→ context.rs:380-386 → observer.rs:369-398：**无界（ceiling==0）时仍每指令执行一次 `self.fuel.fetch_add(units, Relaxed)`（observer.rs:389）**，外加 cancel/decrease 两个 Option 分支。15 次原子 RMW/迭代。
- **估计**：relaxed RMW 单线程 ~3-8ns → **~45-120ns/迭代（8-20%）**，是当前最大单点且纯机械。
- **修复方向**：块计费——run_loop 内放本地计数器，每 N（16-64）条指令 `spend_fuel_by(N)`；pause 轮询保持每指令（便宜：一个 Option 分支 + 两个 flag 读）。**风险**：fuel 计数粒度变粗（中途读取的计数滞后 ≤N）、取消响应延迟 ≤N 指令——需要预算/取消合同（benchmarks.md 预算层、condition 合同）修订一条"块粒度"注记；fuel_ceiling 拒绝点也移动。属合同层改动，不是纯机械优化。

### PF-3 非 native 调用的实参 Vec 中转（静态 arity 未利用）
- **证据**：engine.rs:1020 `let args: Vec<Value> = stack.drain(start..).collect();` —— 每个非 native 调用（编译调用/解释调用/continuation）分配一次 Vec；而 `Instruction::Call(n)` 的 n 是**编译期已知的静态实参数**（types.rs:423-424），bind_locals（engine.rs:240-273）却仍做运行时 arity 检查再逐个 into_iter。
- **估计**：malloc/free 对 ~15-30ns/调用；recursion_unit/fib ~3-6%；sum_loop 的 inc 调用也吃一次。
- **修复方向**：`bind_locals` 增加"从 drain 迭代器直迁"变体，n==required（非 rest）时跳过 arity 分支；保持错误信息路径（wrong_arg_count）在 n≠required 时不变。风险低-中：touch bind_locals 签名（ADR-038 已定借用协议，此为内部变体）。

### PF-4 Const 常量每次执行重建
- **证据**：engine.rs:852-853 `indexed_constant(&module.constants, *i)` → convert.rs:897-935 `constant_to_value`：每次 Const 执行**从 Constant 递归重建 Value**——String/Symbol/Keyword 每次 `s.clone()`（分配），List/Vector/Map 每次重建 `Arc<im::Vector>` 并递归克隆元素。
- **估计**：主锚点近零（其常量是 Integer，值类型内联）；对含字面量字符串/集合字面量的程序按每次执行 O(字面量大小) 计，编译轴与生产轴（宏展开 `list 'if ...` 类）显著。
- **修复**：解码期（value_to_artifact）一次性物化 `Vec<Value>` 存进 artifact，Const 变 32B Value clone（堆变体为 Arc 引用计数）。注意 ADR-039 的教训：物化值住进 `Arc<ModuleArtifact>` 会引入 Gc 环风险（artifact 里不能有 Gc 句柄——types.rs:52-60 注释明说）——String/Symbol/Keyword/Integer/Float/BigInt 都非 Gc，安全；List/Vector 的 `Arc<im::Vector<Value>>` 内含 Value 可能藏 Gc（Function）——字面量常量不含函数值，需 validate 钉住"常量闭包自由"。中风险，收益偏编译轴。

### PF-5 code/constants 用 im::Vector 存储（RRB 取指）
- **证据**：types.rs:147 `pub code: Vector<Instruction>`、types.rs:39 `constants: Vector<Constant>`。AR-09 已把取指改为借用 `&Instruction`，但 `Vector::get(pc)` 仍走 im RRB 树索引（长度检查 + chunk 偏移），非连续内存 slice。
- **估计**：每取指 ~2-5ns → 主锚点 ~30-75ns/迭代（5-13%）。Instruction 本身 `derive(Clone)` 含堆字段（Handler 的 Vec、RestartCase 的 Vec），slice 化后取指仅是指针加法。
- **修复**：解码后转 `Box<[Instruction]>`（或 `Arc<Vec>`），wire 与 `Instruction` 枚举不变（纯内部结构，与 AR-07 槽表同性质）。风险低；`validate_function` 遍历一次即可完成转换。

### PF-6 Global 槽验证路径的每步 Gc 句柄克隆
- **证据**：engine.rs:2442-2464（`SlotEvidence::verify`：`let mut cursor = Some(env.clone())`，每走一层 `scope.parent()` 克隆一次 `Gc<Env>`）与 engine.rs:2404-2434（`resolve_slot_target` 同型）。每次 verify = 深度 × 2 次原子增减（Gc clone/drop，见 PF-8）。主锚点 3 条 Global/迭代 × 2 层链。
- **估计**：~20-40ns/迭代（3-7%）。
- **修复**：verify 改为对 `&Env` 的引用遍历（`outer.as_ref()` 借用链，无需克隆——链的存活由帧 env 句柄保证）；resolve_slot_target 需要 capture 的 `Gc<Env>` 所有权，可只克隆命中层。风险低。

### PF-7 解释态 stdlib 函数调用（结构性最大项）
- **证据**：stdlib 经 `bootstrap_source_in`→`eval_in_env` 以 **AST 解释态**装载（bootstrap.rs:236-261），`inc`/`dec`/`zero?`/`map` 等全是 `compiled: None` 的 Function（core.zio:16）。编译代码里 `(inc i)` 走 engine.rs:1154-1157 → `call_value`（engine.rs:66）→ `eval::apply`（eval.rs:567-617）：enter_depth 原子对 + `stacker::maybe_grow` 检查 + `Env::bind`（**Gc::new(Env) = malloc + registry HashMap insert + maybe_collect**，gc.rs:394-413；每个参数 `env.set` = data HashMap insert + imports borrow/remove + generation bump，env.rs:145-151）+ `eval_expr` 对 `(+ x 1)` 的完整 Sexp 树求值（含符号 `+` 的字符串 key env 链查找）。用完的 Env 立刻 drop → registry `erase`（又一次 HashMap remove）。
- **估计**：**150-300ns/解释调用**（其中 Gc 注册/注销 ~40-80ns、AST 求值 ~80-150ns、其余 ~30-70ns）。sum_loop 每迭代一次 → **主锚点的 ~25-50%**。这解释了 §5.3 残差"闭包调用路径与 native 体自身工作"。
- **杠杆**：stdlib 预编译——compiler 安装完成后把 core.zio 编译成 artifact 重装（或缓存 artifact 模板）。`inc` 变编译函数后走 PF-1 修好的编译调用快路径（Outcome::Call，无 Gc Env 分配——VM 局部槽代替 env 链）。**代价**：自举固定点/合同面（self_hosting、vm_loader_contract）、冷启动成本（bench.sh 冷窗口会吃编译开销，需评估 artifact 缓存）、WP-02 装载语义。**属 WP 路线级**，非本轮小包。

### PF-8 Gc 句柄克隆的共享 Rc<Heap> 原子
- **证据**：gc.rs:425-436（Clone：strong Cell + **`Rc::clone(&self.heap)`——全堆共享一个 Rc 强计数缓存行**，每次克隆/丢弃一对原子 RMW）、gc.rs:438-453（Drop）。热点：Global 槽读（engine.rs:930-935 slot_value clone）、LocalSlot::Shared 读、函数值入栈出栈。
- **估计**：~2-6ns/对；每迭代 6-10 对 → ~15-50ns/迭代（3-9%）。
- **修复方向**：句柄改为裸指针 + 约定句柄不逃逸（或堆指针延迟解析）。**结构性改造，触碰 ADR-031 heap 单线程纪律的根基**，收益需实测，仅记录不建议本轮动。

### PF-9 Return/TailCall 的动态帧 RefCell 检查
- **证据**：engine.rs:981-992（每 TailCall borrow 一次 dyn_frames 查 owner_depth）、engine.rs:1198-1209（每 Return borrow 一次）。
- **估计**：~2-8ns/次。语义保持的快路径（帧链空时跳过）需要跨共享链（嵌套 call_value 循环共享 dyn_frames）的失效推理，易错。
- **结论**：收益小、正确性推理重，**记录但不建议做**（除非 PF-2 块计费顺带覆盖）。

### PF-10 execute_module 的逐次解码 + artifact 深克隆
- **证据**：loader.rs:368-373（每次 execute_module 从 Value map 重新 `value_to_artifact`）+ frontend.rs:395（`Arc::new(artifact.clone())` 全量深克隆 FunctionRecord/Instruction）。
- **估计**：主锚点摊销近零（10000 迭代摊一次）；是**生产逐 form 固定开销与短程序轴**的一部分（与 §5.5 条 6/WP-04 重叠）。
- **修复**：run_forms 路径直接持有 artifact（编译产物不落 Value map 再解），或 execute_module 接受缓存 artifact。中风险（触碰 WP-02 逐 form 装载合同的实现面）。

### 已排除的候选
- **match 派发顺序**：40+ 变体枚举，rustc 生成跳转表概率高，重排收益≈0（估计），不做；
- **per-call enter_depth/DepthGuard**（engine.rs:1113-1121 + observer.rs:417-423，原子对）：bounded_execution 合同本体，不动；
- **GC 本身**：§5.3 单项排除法已证非主锚点因素（循环内唯一 Gc 分配来自 PF-7 的 inc Env）。

---

## §3 明确不建议做的优化（SICP 视角）

以 eval/apply 作为语言核心模型的可读性与既钉语义为准绳：

1. **NaN-box**（§5.5 条 3 的备选项）。ADR-040 约束行已明确"不 NaN-box"。理由：全 match 点位操作迁移（量级 ≥ AR-06/08 两次之和）、Value 从"带判别标签的普通 enum"变成位技巧，eval/apply 每个分支的可读性受损；且 32B→16B 的剩余收益（估计 5-15%）远小于前三次杠杆的边际。**继续推迟，除非实测证明 32B 句柄仍是主导成本**。
2. **unsafe 去边界检查**。AR-09 合同明文"不为微优化引入 unsafe"。`code.get(pc)` / `locals.get(i)` 的 Result 边界是 fail-closed 纪律（convert.rs validate 只保证合法 artifact，运行时自宿/反序列化产物不可全信）。
3. **撤掉每指令 fuel 计费（改为每调用计费）**。benchmarks.md"预算与取消"层 + condition 合同以"每条指令都过检查点"为语义；弱化后 ceiling 不再是 ceiling（"a ceiling that only one path honours is not a ceiling"，context.rs:80-87）。PF-2 的块计费是唯一可接受的折中，且需合同修订。
4. **call/cc 快照惰性化/写时复制**。`CapturedFrame::of` 的整链克隆（engine.rs:433-448）就是 multi-shot 语义本体（ADR-023：快照克隆、env 共享句柄、set! 效果跨调用持久）；dynamic-wind 的 owner/prefix 检查（engine.rs:981-992/1736-1757）是 WP-06 slice 2 的合同。任何"只在实际 invoke 时才拷"的优化都会改变 pause=freeze（ADR-032）的观察结果。**不碰**。
5. **Env 字符串 key → intern id**。触碰 ADR-031（字符串/符号内联表示）、WP-07 package 的 spelling-based 解析细则（context.rs 细则 1）、以及 Env 作为教学对象的可读性。若做须以 ADR 立项 + 实测，非热点清单顺手项。
6. **为 stage0_ast 数字优化 AST 解释器**。基准文件头明文 stage0 "NOT the production semantic authority"；它是 SICP 教学面（eval/apply 的直接对应物）。微优化它会伤教学可读性且不改善生产轴。
7. **跨模块推测缓存/多态内联缓存**。ADR-039 明确不做（"单代际校验足够本杠杆"）；模块重定义/宏变化的失效面复杂，收益未测。
8. **合并 legacy Handler 表与 DynFrame 两套边界**（以减少 Return 双检查）。condition 合同 §3-§5 分节钉住两者交错语义（push order interleaving），合并是大手术；PF-9 已定性为低收益。

---

## §4 下一批性能工作建议排序

前置纪律：**主会话 Criterion 窗口关闭前不落任何代码改动**（本报告全部为建议）。排序按"收益/风险/批次归属"：

| 序 | 项 | 预期收益（估计） | 涉及文件 | 风险 | 归属 |
| --- | --- | --- | --- | --- | --- |
| 1 | PF-1 观测门内移（callee_name 克隆） | 编译调用轴 −3~5%（recursion/fib） | engine.rs | 极低，一行 | **本轮重构收尾卫生包**（AR-09 对照关闭后立即落，可与 AR-09 提交同批或紧随） |
| 2 | PF-6 verify/resolve 引用化遍历 | 主锚点 −3~7% | engine.rs | 低 | 同上，与 PF-1 打包为 AR-09b 小对照 |
| 3 | PF-5 code/constants slice 化 | 主锚点 −5~13% | types.rs、convert.rs、engine.rs（wire 不变） | 低（解码期一次转换 + validate 钉合法） | 本轮后续独立小包（Criterion 单独对照） |
| 4 | PF-3 实参直迁 bind_locals | recursion/fib −3~6%，主锚点 −2~4% | engine.rs | 中（rest/arity 错误路径保持） | 本轮或紧随小包；ADR-038 内部变体不涉公开签名 |
| 5 | PF-2 fuel 块计费 | 主锚点 −8~20%（最大机械杠杆） | engine.rs、context.rs、observer.rs + 预算/取消合同注记 | 中（合同修订：计费粒度、取消延迟 ≤N、拒绝点移动；暂停捕获点保持每指令） | **独立小包**（先立合同细则再动手，AR 系列可续号）；不建议与 1-4 混在一个对照窗 |
| 6 | PF-4 常量解码期物化 | 编译轴/字面量程序明显，主锚点近零 | convert.rs、types.rs、engine.rs | 中（Gc-free 常量约束需 validate 钉住） | **WP-04 编译轴**一并（与 PF-10 同窗） |
| 7 | PF-10 逐 form artifact 直通 | 生产轴/短程序固定开销 | loader.rs、frontend.rs | 中（WP-02 装载合同实现面） | WP-04 |
| 8 | PF-7 stdlib 预编译 | 主锚点 −25~50%（最大结构杠杆） | bootstrap.rs、vm/loader.rs、自举固定点合同 | 高（固定点/冷启动/装载语义三面） | **WP 路线立项**（新 WP 或并入 WP-04）；先跑冷启动影响实测再定细则 |
| 9 | PF-8 Gc 句柄去 Rc | 3-9%（需实测） | gc.rs | 高（ADR-031 根基） | 仅记录，待 heap 基准（benchmarks.md 长会话层）存在后再议 |
| 10 | PF-9 Return/TailCall 快路径 | 1-3% | engine.rs | 中（共享链失效推理） | 不建议单独做；PF-2 落地时可顺带评估 |

**量级推演**（静态估计，非承诺）：571ns →（1+2+3+4）≈ 470-520ns →（+5）≈ 420-480ns →（+8）≈ 300-380ns。§5.5 的 150-250ns 目标仍需 §5.5 条 5（JIT/ZIR）或指令特化（superword/inline cache 深化），属下一个大阶段。

**测量补课**（零代码、纯台账）：AR-09 提交后补一轮 bench.sh 冷窗口（AR-07 以来缺）；把 26 项基准逐项数字落进 audit-remediation 执行记录或 benchmarks/ 证据位，消除"27 项全改善"式汇总；benchmarks.md 规划的集合派发/整数/长会话层仍空，优先补 GC 暂停分布（PF-7/8 的裁决依据）。

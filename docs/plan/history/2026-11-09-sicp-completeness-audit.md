# zio SICP 完备性实证审核 + 性能复测 — 2026-11-09

审核对象:dev @ 45e808c(AR-02~05 修复后),经临时 worktree 构建的 release 二进制。方法:**SICP 检验哲学**——完备性不靠清单,靠实证:能否用 zio 写出 SICP 五章的关键程序(七个检验 S1–S7,全部实跑、结果逐一核对);性能用 `tools/bench.sh` 冷窗口(16 项 completed / SBCL skipped)+ 热执行探针(3 样本中位)+ SICP 型负载。与 [2026-11-08 语法性能审核](2026-11-08-syntax-performance-audit.md) 互补:上轮是文档↔实现对账 + 归因,本轮是**能力实证 + 两个新缺陷发现**。

## 0. 执行摘要

1. **SICP 核心思想全部可表达(7/7)**:高阶抽象、数据导向多重表示、符号求导、闭包环境模型、手写惰性流(宏+memoize)、**元循环求值器(用 zio 写的 eval/apply 能解释 zio 子集)**、CPS 非确定性 amb——"eval/apply 环"闭合,SICP 的语言自举检验通过。
2. **新发现 P1 缺陷:VM call-cc 在非尾位置(实参/initializer)跳转栈序错乱**。`(+ 100 (call-cc (fn [k] (k 5))))`、`(println (call-cc …))`、`(let [x (call-cc …)] …)` 全部失败("not a function: …",实参落到 callee 槽);错误发生在续体恢复点,try/catch 无法捕获。尾位置与顶层直接求值正确。WP-06 的 continuation_contract(10 项)未覆盖非尾形态。amb 经典实现受此阻塞,S7 改用 SICP 4.3.3 的显式 CPS 通过。
3. **SICP 视角的结构差异(设计而非缺陷,建议 book 章节)**:无点对原语(`cons` 的 cdr 必须是 list,Clojure 式);无可变 pair(set-car!/set-cdr!)→ SICP 环境模型/流原语需用闭包 cell 与二元表绕道实现(均可行,表达风格改变)。
4. **性能复测与上轮一致**:热执行 sum 10M ≈ **986ns/迭代**、fib30 ≈ **1163ns/调用**;落后 CPython self **~25×**、V8 self 数百倍——与上轮 907ns/1062ns 同量级(样本噪声),AR-06 归因(72B Value、实参 im::Vector 构建、无调用点缓存)依然成立。
5. **过程发现**:工作区有 **AR-06 未提交中间态(trait 签名 `&[Value]` 迁移半途,35 个编译错误)**——本轮全部测量基于干净 worktree(45e808c),未触碰工作区;`target/release/zio-cli`(12:42)是 AR-03 之前的旧产物,勿直接用于验证新特性。

## 1. 检验环境

| 项 | 值 |
| --- | --- |
| zio | dev @ 45e808c,git worktree(/tmp/zio-audit-wt)cargo build --release |
| 对照 | Python 3.9.6(cpython3)/ Node v26(V8)/ Rust rustc-O2,均 bench.sh 冷窗口 |
| 机器 | Apple M4 / macOS 26.x;SBCL 未安装(skipped) |
| 工件 | /tmp/zio-sicp/(S1–S7 程序 + 探针);bench JSONL /tmp/zio-sicp/bench-2026-11-08.jsonl |

## 2. SICP 七大检验(S1–S7)

判定口径:程序产出与 SICP 教材语义一致(手算核对),全部经 CLI(编译→VM 路径)运行。

| # | SICP 章节 | 检验内容 | 结果 |
| --- | --- | --- | --- |
| S1 | 1.3 高阶抽象 | sum 抽象(π 近似 3.14139、Simpson 0.25)、compose/repeated/smooth/curry2、不动点(黄金比 1.61803)、平均阻尼 | **通过** |
| S2 | 2.1/2.4/2.5 数据抽象 | 有理数(约分 5/6、符号归位)、标签分派、**数据导向操作表**(嵌套 hash-map + put/get)、apply-generic、add-complex 多重表示 | **通过**(表示绕道见 §3.2) |
| S3 | 2.3.2/2.3.3 符号数据 | deriv 求导含化简(`(deriv '(* (* x y) (+ x 3)) 'x)` → `(+ (* y (+ x 3)) (* x y))` ✓)、eq?/symbol?/quote、二叉树集合 | **通过** |
| S4 | 3.1/3.3 状态与环境 | make-withdraw(独立环境)、make-account(闭包+set!)、accumulator/monitored、**局部表(闭包捕获可变 map)**、connector | **通过** |
| S5 | 3.5 流 | defmacro delay/cons-stream + memo-proc(闭包 set! memoize)、整数流、**素数筛(第 100 素数 = 541)**、fibs、π 级数(99 项 3.13659)、序列范式 | **通过** |
| S6 | 4.1 元循环求值器 | zio 写的 eval/apply:quote/if/fn/def/set!/do/cond/let、闭包环境(闭包 cell 环境)、递归 fact 10=3628800、元语言内高阶与状态闭环(acc withdraw 60→20→balance 20) | **通过** |
| S7 | 4.3 非确定性求值 | amb 回溯:经典 call-cc 版**被 P1 缺陷阻塞**;**CPS 版**(分析式求值器思想)通过——首解 [3 4 5]、全解计数 12、3 人 3 楼约束 puzzle [1 4 2] | **通过**(CPS 版) |

第五章(寄存器机器/显式控制求值器)以已实测的 TCO 对应:函数级尾调用 2M 帧零栈耗(上轮钉住),CPS amb(数千层续体链)全程零栈增长佐证。

## 3. SICP 视角的发现

### 3.1 新缺陷(P1,已定位未修)

**VM call-cc 非尾位置跳转栈序错乱**:

```
(println (+ 100 (call-cc (fn [k] (k 5)))))            ; Error: not a function: integer 100
(println (call-cc (fn [k] (k 5))))                    ; Error: not a function: integer 5
(let [x (call-cc (fn [k] (k 5)))] (+ x 1))            ; Error: not a function: integer 6
(call-cc (fn [k] (k 5)))                              ; 5(顶层直接求值,正确)
(defn f [] (call-cc (fn [k] (k 99) 42))) (println (f)) ; 99(尾位置,正确)
```

现象:k 跳转恢复时,捕获时刻已压栈的 callee/实参被错位到 callee 槽(对应 WP-06 备忘"栈序教训:emit 捕获在编 f 之前会把 k 排在 callee 位"——当时只修了直接调用形态)。错误发生在续体恢复点,**穿 try/catch**(ContinuationTransfer 类)。影响面:所有非尾位置 call-cc——任何把 call/cc 当一等控制原语的实际程序都会命中;continuation_contract(10 项)只测了直接/尾位置形态,建议补合同矩阵(实参位/initializer 位/嵌套/跨 form)。修复方向:compiler.zio 的 call-cc lowering 在捕获点保存完整操作数栈切片并按槽位恢复(与快照克隆同机制),或要求捕获只发生在"清洁栈"(调用点下沉)。

### 3.2 结构差异(设计选择,建议 syntax-reference/book 显著标注)

| 差异 | SICP 假设 | zio 现状 | 绕道(已实证) |
| --- | --- | --- | --- |
| pair 原语 | cons/car/cdr 构造任意(含非正规)对 | `cons` cdr 必须是 list;`(cons 1 2)` 类型化拒绝;`(1 . 2)` 点对不存在 | 二元正规表/向量当 pair;流用 `[head memo-thunk]` 表 |
| 可变 pair | set-car!/set-cdr! 变异结构 | 表不可变 | 闭包 + set! 捕获绑定 = 可变 cell(S4/S6 环境、S5 memoize) |
| delay/force/cons-stream | 特殊形式 | 无(设计选择:无惰性序列) | defmacro + memo-proc 手写,S5 全套通过 |
| amb | 求值器内置 | 无;call-cc 非尾位置缺陷 | CPS 显式续体(S7,SICP 4.3.3 原方案) |
| 全局 put/get 操作表 | SICP 3.3.3 表 | put/get 是集合操作,非全局表 | 嵌套 hash-map + set! 持有(S2) |

### 3.3 顺带实证的语义细节

- `range` 返回 **vector**(car/cdr 拒绝)——与 list 操作族之间需显式 `apply list` 转换;SICP 风格代码建议 stdlib 提供 `range-list` 或让 range 产 list(需权衡 Clojure 惯例)。
- 元循环求值器依赖的全部原语(car/cdr/cons/eq?/symbol?/number?/apply/…)齐备;`fn` 参数表是 vector,元实现需 `params-to-list`(S6 内已绕)。
- cond 子句为列表形态 `(else ...)`(与 CL/R7RS 一致);`:else` 关键字形态不存在(上轮 §2.3 未列,补充进陷阱清单)。

## 4. 性能复测(2026-11-08/09,M4,release)

### 4.1 bench.sh 冷窗口(全新进程,结果先验证;16 completed / SBCL skipped)

| 负载 | Rust self | Node/V8 self | Python self | zio 冷窗口(bootstrap+编译+执行) |
| --- | --- | --- | --- | --- |
| sum 10M | 2.95ms | 24.1ms | 398ms | **9788ms** |
| fn_call 10M | 9.5ms | 4.4ms | 577ms | **14456ms** |
| map 1000×1000 | 0.32ms | 5.7ms | 17.2ms | **3843ms** |
| fib 30 | 2.1ms | 4.5ms | 116ms | **3185ms** |

### 4.2 热执行与比率(减 noop ~10ms)

| 指标 | 实测 | 对比 self |
| --- | --- | --- |
| sum 10M 循环 | 9.86s ⇒ **986ns/迭代** | CPython 398ms ⇒ **~25×**;V8 24ms ⇒ ~409×;Rust 2.95ms ⇒ ~3341× |
| fib 30(2.69M 调用) | 3.13s ⇒ **~1163ns/调用** | CPython 116ms ⇒ ~27×;V8 4.5ms ⇒ ~696× |
| 与上轮(907ns/1062ns)偏差 | +9%/+9% | 同机不同时段样本噪声,量级结论不变 |

### 4.3 SICP 型负载(冷进程,含 bootstrap+编译)

| 负载 | 时间 | 备注 |
| --- | --- | --- |
| S6 元循环求值器(fact/sum/sq/acc 全套) | 0.70s | 编译主导(~200 forms,复现 WP-04 "每 form 2–4ms");元解释执行占比小 |
| S7 CPS 穷举(8000 组合 × 3 层选择 + 回溯) | 0.25s | 纯执行 ~50ms ⇒ 每 CPS 续体调用 ~数百 ns;TCO 无栈增长 |
| S5 流(1 万整数 + 素数筛至 541 + π 级数) | 0.24s | memoize 生效,无重算爆量 |

### 4.4 结论

与上轮 §5 归因完全一致:热执行 ~1µs/迭代、落后 CPython ~25×、V8 数百倍;根因是 **72B Value + 实参 im::Vector 构建 + 通用调用机器 + 无调用点缓存**(AR-06/07/08 目标),与 JIT 缺失无关。SICP 负载证明:解释器自身的解释开销(元循环)与回溯(CPS)在当前性能下完全可用,瓶颈不在这些范式而在**原始循环/调用吞吐**与**编译期每 form 成本**。

## 5. SICP 章节完备性对照

| SICP 章 | 主题 | zio 状态 |
| --- | --- | --- |
| 1 构造抽象过程 | 高阶/lambda/递归迭代/TCO | **完备**(S1 + 2M 帧 TCO) |
| 2 构造数据抽象 | pair 闭包性质/数据导向/符号 | **可表达**(绕道:正规表替 pair) |
| 3 模块化/状态/流 | set!/环境/可变数据/惰性流 | **完备**(闭包 cell + 宏 delay) |
| 4 元语言抽象 | 元循环求值器/amb/惰性求值器 | **可表达**(S6 ✓;amb 走 CPS) |
| 5 寄存器机器 | 显式控制/TCO | TCO 实测 ✓;模拟器未检验(机制:闭包+defstruct 足够) |

**总体判定**:zio 已具备承载 SICP 全部核心思想的语义基础——"Lisp 是元语言"的自举能力(S6)是其最强项;三个表示层差异(pair/可变结构/惰性原语)需要在 book 里加一章"zio 与 SICP 的表示对照",并建议 stdlib 提供 `mutable-cell`/`range-list` 两个小原语把绕道成本降到最低。

## 6. 建议清单

1. **修 P1 call-cc 非尾位置**(§3.1):先补 continuation_contract 形态矩阵(红),再改 compiler.zio lowering(捕获点保存完整栈快照而非仅 pc),验收含 `(let [x (call-cc …)] …)`、实参位、嵌套 amb 形态。
2. book 增补"zio 与 SICP 表示对照"章(§3.2 表);`#(1 . 2)` 点对歧义与 cond 的 `(else ...)` 形态并入陷阱清单。
3. stdlib 小切片:`range-list`(或 range 版本标志)、`mutable-cell`(get/set!)、`stream` 基元组(delay/force/cons-stream 宏进 core)——SICP 式教学路径一键可用。
4. AR-06 锚点衔接:本轮热执行 986ns/iter 是 AR-06 改造前最后基线之一(与 AR-06 批次 3 锚点 1.365µs/10k 短循环同源不同负载);AR-06 合入后用**同一批 S1–S7 程序**复测,可得范式级(而不仅循环级)前后对照。
5. 工作区纪律提醒:AR-06 中间态未提交期间,验证新行为一律走干净 worktree(本轮方法可直接复用)。

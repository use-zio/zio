# zio 语法与性能审核报告 — 2026-11-08

审核对象:dev @ 49a368c(WP-07 关账后)。方法:文档(§book/§docs/§plan)与实现三方对账 + 40 余组实测探针 + `tools/bench.sh` 跨语言基准(17 项全绿)+ Criterion(release,缩样本)+ macOS `sample` 对符号化 release 二进制的 3 秒采样(2015 样本落在 run_loop)。所有数字标注测量窗口;未经实测的对照语言行为标注为通识。

## 0. 执行摘要

1. **核心语言面完备且诚实**:33 个特殊形式、错误/condition/restart/清理、一等续体(multi-shot)、dynamic-wind、模块冲突类型化、WP-07 符号 Package——每一项都有合同;文档"当前规则/边界"纪律让文档与实现偏差近乎为零(本次对账未发现文档假称能力)。
2. **两处实测缺陷**:P1——编译路径上所有字符字面量损坏为 `#`(自 v0.2.0 潜伏,无合同覆盖);P2——`zio_bench.rs` 的 `sum_loop_unit` 循环条件反置(基准测的是空程序)。
3. **标准库是最大的完备性缺口**:gensym、abs/min/max、reverse、when/unless、every?、字符串工具、时间原语等成片缺失;`0xff` 读成**符号**。
4. **性能:热 VM 907ns/迭代、1062ns/调用**——落后 CPython 3.9 约 23×,V8 约 180×。profiler 归因明确:**~34% 时间在实参 im::Vector 构建(memmove 主导)**、~20% 在通用调用机器、~13% 才是真实算术、~9% 在字符串 key 全局查找。根源是**值表示(72B/值)与无缓存调用**,与 JIT 缺失无关的两项结构性成本。
5. **被验证的强项(此前未钉住)**:函数级尾调用 2M 帧零栈消耗(Scheme 级 TCO);`=` 跨宽度 false、错误 span、宏两阶段等边界与文档一致。

## 1. 测量环境与边界

| 项 | 值 |
| --- | --- |
| 机器 | Apple M4(10 核)/ macOS 26.6.2 / rustc 1.99.1 |
| 构建 | release(strip 关闭的符号化副本仅用于 profiling,优化选项不变) |
| 对照 | Python 3.9.6(无 adaptive 特化)、Node v26.12.0(V8) |
| 未测 | SBCL(未安装,bench.sh 按合同记 skipped);JVM/Clojure、Racket、LuaJIT 均未实测,对比以通识标注 |
| 产物 | `/tmp/zio-bench-run.jsonl`(bench.sh);Criterion 数据在 `target/criterion/` |

## 2. 语法完备性审核

### 2.1 实测语言面盘点

- **特殊形式 33 个**(AST 面与 VM 面一致;call-cc/dynamic-wind 在 AST 面类型化拒绝,VM 唯一权威,符合 ADR-021):quote/quasiquote/unquote(-splicing)/set!/def/defn/if/do/fn/let/let*/loop/recur/defmacro/and/or/cond/module/require/export/defclass/defgeneric/defmethod/call-next-method/defpackage/try/with-handlers/restart-case/invoke-restart/find-restart/unwind-protect/condition?/signal-condition!/error!。
- **natives ≈120**(14 个域文件)+ stdlib core.zio 30 个(defstruct/线程宏 →//->>/assoc 系/take/drop/first/last…)。
- **reader**:整数(i64 超界→精确 bigint)/浮点/字符串(5 种转义)/4 种字符字面量/关键字/符号/列表/向量 `#()`/映射/集合 `#{}`/quote 三糖;**不支持**:块注释、`#_`、hex/binary/下划线数字字面量、`#\uxxx`、正则、tagged 字面量、dotted pair(点读作普通符号)。
- **错误系统**:try/catch、condition/handler/restart、unwind-protect、dynamic-wind、call-cc(multi-shot)、会话暂停恢复——错误 span/类别/来源四项独立观察。

### 2.2 缺陷清单

| 级别 | 缺陷 | 证据 |
| --- | --- | --- |
| P1 | **编译路径字符字面量全部损坏为 `#`**:`(char->integer #\a)` 经 CLI 返回 35;AST 路径正确(97)。根因:`zc-const-tag`(compiler.zio:80)用 `(str x)` 得 `#\a`(3 字符),`vm/convert.rs:753` 解码取首字符。无合同覆盖编译路径字符值 | 探针 + 源码双面闭合 |
| P2 | **基准 `sum_loop_unit` 条件反置**:`(if (< i 10000) total (recur …))` 零次循环;`vm_execute_precompiled/sum_loop_unit` 12.2µs 是空程序;`stage0_ast/loop_1k/10k` 实为递归 countdown,名字误导 | 源码检查 |
| P3 | reader 不一致:`#tag...` 静默读成符号(`#car` 成合法符号),`#"..."` 则报错;`(1 . 2)` 是含 `.` 符号的 3 元素列表,打印与 CL 点对文本不可区分 | 探针 |

### 2.3 语义陷阱(建议 syntax-reference 显式标注)

1. `mod` 名实不符:`(mod -7 2)` = `-1`(C/CL `rem` 截断语义顶着 Clojure/Scheme `mod` 的名字,后者返回 1)。
2. `get` 两参缺键报类型化错误(非 nil);三参才有默认值。
3. `(= 1 1.0)` → false(Clojure 兼容;Scheme 用户预期 true)。
4. `str-split`/`str-join` 分隔符在前且 join 为变参,与 Clojure 相反。
5. `set!` 对不存在名称是**创建**绑定(Scheme/CL 均报错)。
6. 未知字符串转义保留原文(`\u41` 不报错)。

### 2.4 缺口清单(实测确认不存在)

- **高**:gensym(defmacro 无卫生、无 gensym)、abs/min/max、reverse、when/unless、every?、merge/update/update-in、contains?、字符串大小写/替换/子串/索引/迭代(`slice`/`first` 拒绝字符串)、string↔number、时间原语(now/计时)、format。
- **中**:hex/binary 数字字面量、1 参 sort、apply 混插实参、zip/concat/flatten/partition/group-by/frequencies/interpose、not=、hash-map 构造器、char<? 系列、位运算、rand、case/letfn/as->/cond->/dotimes。
- **设计选择(有文档边界,不算缺口)**:无解构、单 arity、keyword/集合不可调用、无惰性序列、无 atom/box(单线程纪律)、并发为同步占位(ADR-012)。

## 3. 与主流 Lisp 对照

### 3.1 维度对照(✓=等价可用,◐=部分/占位,✗=缺失)

| 维度 | zio | Scheme R7RS | Common Lisp | Clojure | Racket |
| --- | --- | --- | --- | --- | --- |
| 词法/字面量 | ◐ | ✓ | ✓ | ✓ | ✓ |
| 数值塔 | ◐(bigint 已入,无 ratio/complex) | ✓ | ✓ | ✓(溢出自动升 BigInt) | ✓ |
| 绑定/作用域 | ◐(let 双形式均顺序;无解构/letfn/letrec 名义) | ✓ | ✓ | ✓ | ✓ |
| 函数 | ◐(单 arity+rest;无可选/关键词参数) | ✓ | ✓(可选/关键词/rest 完整) | ✓(多 arity) | ✓ |
| 尾调用 | **✓(实测 2M 帧零栈耗)** | ✓(规范要求) | ◐(实现级保证) | ◐(仅 recur) | ✓ |
| 宏 | ◐(defmacro 无卫生;syntax-rules 半卫生;无 gensym) | ✓(卫生) | ✓(非卫生但完整包系统) | ✓(含 reader 条件) | ✓(最强:语法坡/作用域臂) |
| 一等续体 | **✓(multi-shot+dynamic-wind+暂停恢复,超多数实现)** | call/cc ✓ | ✓(CL 稀少使用) | ✗ | ✓ |
| 错误/恢复 | **✓(condition+handler+restart+清理,合同化)** | ◐(guard) | ✓(最完整) | ◐(ex-info 简化) | ✓ |
| 对象系统 | ◐(CLOS 式多分派+方法组合;无 AMOP/类重定义) | 外部库 | ✓(CLOS+MOP) | ✓(multimethod/protocol/record) | ✓(classes+units) |
| 模块/命名空间 | ✓(类型化冲突/活限定名/Package 身份) | ✓(库) | ✓(包) | ✓(ns 最成熟) | ✓(unit/phase) |
| 并发 | ✗(同步占位,ADR-012) | SRFI-18 | ✓(线程) | ✓(最完整) | ✓ |
| 标准库广度 | ✗(见 §2.4) | ✓ | ✓(最大) | ✓ | ✓ |
| 工具链 | ◐(fmt/LSP/Tree-sitter/镜像/自举;无 debugger) | 外部 | ✓(SLIME) | ✓(CIDER) | ✓(DrRacket) |

### 3.2 评价

**zio 独有或领先**(相对全部四者):执行面合同化程度——错误四项独立观察(span/类别/来源/历史)、import conflict 类型化、`:refer` 快照 vs 限定名活的二分、查询系统(help/describe-symbol/apropos 不执行目标)、自举固定点字节相等验收、镜像(wire/image)序列化、 fuel/depth/暂停恢复的宿主边界。这套"机制面"纪律在 Lisp 世界里接近 Racket 的工程化程度,但方向不同:Racket 投入在语言坡与教学,zio 投入在**可审计的执行语义**。

**明显落后**:标准库广度(§2.4 缺口清单 ≈ 每家 1980 年代后的标配);宏系统两头不靠——defmacro 缺 gensym 使非卫生宏难写对,syntax-rules 只覆盖单层 ellipsis;数值塔缺 ratio/complex(Clojure 甚至自动升 BigInt,zio 机器整数溢出报错是显式取舍但需文档强调);词法面缺块注释/`#_`/hex 字面量属易补项。

**定位判断**:zio 当前的完成度画像 = **"内核超过 1990 年 Scheme 实现(续体/恢复/模块),生态层回到 1980 年(库/工具)"**。语言核心已过"能不能写"的门槛;缺口集中在"写了舒服"与"写得快"。

## 4. 与非 Lisp 动态语言对照(要点)

- 对 Python:zio 的错误恢复/续体/多分派强于 Python(try/finally 无 restart 概念);Python 的标准库、迭代器协议(惰性)、f-string、生态全面领先;zio 的 72B 值 vs CPython 3.11 特化解释器的 ~15ns/迭代是数量级差距。
- 对 JavaScript:V8 JIT + 形状内联使 V8 快 2 个数量级;zio 的 `nil`/`false` 双假值与 JS 的 falsy 集合不同,zio 的 `=` 跨宽度 false 与 JS `===` 精神一致。
- 对 Lua(LuaJIT 之外):zio 控制流原语(call-cc/restart)远强;Lua 的表统一数据模型 + 协程更简单实用;zio 模块系统类型化冲突更严谨。
- 通用结论:**zio 的语义池(错误恢复+续体+多分派+模块合同)在动态语言里处于第一梯队;执行效率与库广度处于第二梯队之后。**

## 5. 性能测试与根因

### 5.1 跨语言冷窗口(bench.sh,全新进程,外部时钟,结果先验证)

| 负载 | Rust(自报) | Node/V8(自报) | Python 3.9(自报) | zio(冷窗口) |
| --- | --- | --- | --- | --- |
| sum 10M | 381ms(3.0ms) | 120ms(51ms) | 1130ms(399ms) | **10422ms** |
| fn_call 10M | 20ms(9.7ms) | 112ms(4.3ms) | 1210ms(662ms) | **13558ms** |
| map 1000×1000 | 20ms(0.25ms) | 116ms(5.6ms) | 1155ms(17.8ms) | **3664ms** |
| fib 30 | 20ms(2.2ms) | 114ms(4.5ms) | 1153ms(123ms) | **3016ms** |

zio 冷窗口含 bootstrap+compile+execute;实测 noop 程序 ≈20ms,小程序成本由**编译主导**(每 form 2–4ms,自举编译器自身跑在 VM 上——复现 WP-04)。

### 5.2 热执行(compile 一次 + 纯 execute,release 实测)

- 10M 循环:**9071ms ⇒ 907ns/迭代**(10 条指令/迭代 ⇒ ~90ns/指令)
- fib 30(2.69M 次调用):**2861ms ⇒ 1062ns/调用**
- AST 解释器 countdown:**1.73µs/调用帧** ⇒ VM 快 ~1.6×
- AST 树遍历器无 JIT 化设计,VM 提速有限属预期,但低于字节码 VM 对树遍历器常见的 3–10×。

### 5.3 profiler 归因(symbolicated release,2015 样本)

| 自耗时占比 | 位置 | 含义 |
| --- | --- | --- |
| **~34%** | `im::Vector::from_iter(Drain)` → `push_back` → **memmove**(565/691) | 每次 `Call` 从操作数栈收集实参进持久化向量;72B/元素的搬运 +  malloc 流量 |
| **~20%** | `call_value` → `eval::apply` | 原生调用走通用机器(TailResult 匹配/重打包),非直通派发 |
| **~13%** | `numeric::add`/`lt` | 程序真实工作只占 ~13% |
| **~9%** | `lookup_global` + `Env::get` | **每次调用按字符串 key 重新解析 `+`/`<`**,无调用点缓存 |
| ~3% | `Value::clone` + `Instruction::clone` + malloc/free | 每指令取指克隆与值克隆 |
| 其余 | run_loop 主体 | spend(1)(1 次原子 + 2 次 dyn 派发)、pause_request(1–2 次 dyn 派发)、闭包包装、双重边界检查 |

### 5.4 为什么"这么差"——与 CPython/V8 的结构性差距

1. **值表示:72 字节/值**。`Value` 枚举中 `im::Vector` 内联占 64B。操作数栈 push/pop、实参收集、值克隆全部是 72B 的 memmove。主流实现栈上是 8B 机器字(CPython PyObject*、V8 tagged、SBCL LispObject)——**这一项就是 9× 的内存流量差**,且与 JIT 无关。
2. **无调用点缓存**:每条 `Global(String)` 指令按字符串在 env 链上重新查找。V8 有 inline cache,CPython 3.11+ 有 adaptive specializing,连 CPython 3.9 都有字典版本探测。zio 的 `+`/`<` 每迭代重查一次。
3. **调用协议重**:实参打包成 im::Vector(持久化 RRB 树,push_back 是 memmove+间歇 malloc),原生函数经 `call_value`→`eval::apply` 泛型机器。V8 调用走寄存器+内联,CPython 帧对象有池化。
4. **无特化/无 JIT**:V8 是 JIT;CPython 3.11+ 特化解释器;SBCL 编译机器码。zio 是纯解释字节码——这是**定位差距**而非缺陷,但 1、2、3 与 JIT 无关,修掉即可进入 CPython 量级。
5. 单项排除法:GC 不是本基准因素(循环无堆分配);fuel 计费有但非主导热点。

### 5.5 改进路线(按杠杆与预期收益排序,均需先测后改)

1. **调用协议改造**:实参以借用操作数栈的 `&[Value]`/小 Vec 直传,原生调用直通派发表(消 §5.3 前两项,~50% 时间)。
2. **调用点缓存 / native 预解析**:编译期把可解析的全局名编成常量槽索引 + 运行时校验版本(消 ~9%)。
3. **Value 瘦身**:`im::Vector` 句柄装箱(64B→8B 句柄)或 NaN-box/enum 拆分,栈操作 72B→16–24B(全局 ~1.5–2.5×)。
4. **指令取指瘦身**:非克隆取指(`&Instruction`)+ 收紧边界检查。
5. 以上合计现实目标:**907ns → 150–250ns/迭代**(CPython 3.9 量级);再往下需要 JIT(ZIR 计划项)。
6. 编译期成本(小程序 2–4ms/form)独立成轴:WP-04 已识别 reader 逐字符模型与每 form 固定开销两个杠杆。

## 6. 建议清单

1. 修 P1 字符缺陷:先定 `str` 对字符的语义细则(或 zc-const-tag 改产单字符),补编译路径字符值 contract。
2. 修 P2/P3 基准与 reader 一致性:`sum_loop_unit` 条件、`stage0/loop_*` 改名或改用真 loop、`#tag` 拒绝或文档化。
3. stdlib 补齐切片(§2.4 高优先组):一次 .zio 切片可清大半。
4. 语义陷阱清单(§2.3)进 syntax-reference"当前规则"列。
5. VM 性能按 §5.5 顺序立项,每步配 Criterion 前后对照(注意先修 §5.1 的基准反置,否则对照锚点是错的)。

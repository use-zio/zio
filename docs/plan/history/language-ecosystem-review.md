# Zio 语言设计与生态评审

当前评审：2026-11-02。状态：**现状审计与建议，未改变语言语义**。2026-10-15 的原评审及其基线、验证记录保留在本文末尾，不能当作本轮验收。

结论：下一步应收敛多执行面的语义、资源和宿主合同，并建立用户能走通的开发／学习路径，而不是继续堆叠语法。当前行为查阅[语言参考](../../book/language-reference.md)，能力成熟度查阅[特性矩阵](../feature-matrix.md)；本文不维护第二套完成状态。

配套：[设计决策清单](language-design-decisions.md) · [生态路线图](ecosystem-roadmap.md) · [交互式决策图（本地 HTML）](design/zio-design-decisions.json)。HTML 可独立打开；其 JSON 位于同目录，可重新生成。HTML 不由当前 Markdown 文档路由自动发布。

既有补充文档：[AI 交互设计](design/ai-language-interaction.md)解释 condition/restart、help/查询、harness 与 MCP 的动机。其草案与当前已实现的同步合同须按特性矩阵分开；远程恢复不由方向获确认推导为已交付。

持续自我进化的历史差距分析见[专项评审](../../blog/continuous-evolution-design.md)，覆盖 durable job、联合快照、训练接口、版本迁移与采用闭环。它不是本轮 GROIZ 现状验收；本轮只核对架构与入口，没有运行其持续演化场景。

## 本轮范围与证据分级

本次只更新评审与计划，不实现 IO、GC、语言语义或网站重构。后续 agent 应先完成相应独立规格，再修改实现。配套：[IO 提案适配评审](specs/2026-11-02-composable-io-review.md)、[四栏目与交互文档评审](specs/2026-11-02-language-docs-site-review.md)、[生态路线](ecosystem-roadmap.md)。

| 标签 | 含义与限制 |
| --- | --- |
| 本轮实际运行 | 本工作环境已观察到输出；现有二进制不等于当前源码 fresh build |
| 源码可见 | 可定位机制与边界，不推导完整场景已通过 |
| 既有测试合同但本轮未运行 | 已有合同或测试锚点，本轮未执行 |
| 历史验收 | 有日期的旧记录，不证明今天仍通过 |
| 已采纳但未实现 | ADR／规格的方向，不等于实现能力 |
| 本次建议 | 待后续采纳；概念记法不能直接作为 API 合同 |

当前检出的图索引名为 `home-lszio-Projects-use-zio-zio` 与 `home-lszio-Projects-use-zio-groiz`，查询均为 ready；没有重建。ready 仅代表可查询，不保证动态分派、宏或跨语言覆盖完整；不能用其他 checkout 的索引或空调用集证明安全。

## A. 双项目架构与可信边界

**Zio 是通用 Lisp；GROIZ 是独立的学习与治理运行平台及消费者，不是语言核心的业务层。** Rust 承担引导实现和可信宿主机制，Zio 库表达可扩展策略。不要把训练引擎、候选评价或晋升政策下沉成语言特殊形式。

下图表达源码依赖或调用方向，不是未来模块清单；授权框表示边界，不表示其内代码已全部安全验收。

```mermaid
%%{init: {"theme": "neutral"}}%%
flowchart TB
  subgraph Consumers["消费者与不同验收入口"]
    Site["Astro 文档 / Playground"] --> Browser["Browser WASM / Worker"]
    GZ["GROIZ tools/groiz → Zio 应用"] --> CLI["Zio CLI"]
    GR["GROIZ native Rust grove-app"]
    MCP["Zio MCP 宿主"]
    WASI["WASI 入口"]
  end
  subgraph Host["可信宿主装配 / 授权边界"]
    CLI --> Native["Native adapters / IoHost / grants"]
    MCP --> Native
    Native --> Core["langs/core：Value / Env / AST / VM / ZOS"]
    CLI --> Libs["libs：std / Numa / Rill / Loom / learning"]
    MCP --> Core
    Browser --> Core
    WASI --> Core
    Libs --> Core
  end
  GR --> Learning["GROIZ native/learning：grove crate"]
  GR --> Core
  Learning --> Core
```

| 层／项目 | 现状与锚点 | 收益 | 缺口／建议 | 证据 |
| --- | --- | --- | --- | --- |
| Zio core | [架构](design/zio-architecture.md)、[Value](../../langs/core/src/value.rs)、[执行器](../../langs/core/src/eval.rs)：Rust AST、Zio 元循环、显式 bytecode VM | 可用同一语义语料约束不同实现，自举不必等于全部宿主重写 | 明确合法阶段差异与不得回退的 VM 路径；不以“有 VM”推导 GC／线程安全 | 源码可见；既有测试合同但本轮未运行 |
| Zio 库／扩展 | [方向](project-direction.md)、`libs/`、`contribs/` | 语言机制与领域策略分层，保留 ZOS 核心 | 源码模块不是独立发布包；用真实项目消费验证包／制品／宿主合同 | 源码可见；本次建议 |
| 站点 | [内容配置](../../apps/site/src/content.config.ts)、[执行控制器](../../apps/site/src/scripts/doc-execution.ts) | Astro/MDX、Pagefind、Worker 已有，评审和嵌套 docs 已递归入路由 | 缺口是发现性与学习组织，不是缺内容导入系统；复用而非另建课程前端 | 源码可见 |
| GROIZ | [README](https://github.com/use-zio/groiz/blob/main/README.md)、[自学习架构](https://github.com/use-zio/groiz/blob/main/docs/self-learning-architecture.md)、[Cargo](https://github.com/use-zio/groiz/blob/main/Cargo.toml) | 独立持久状态、评价、检查点和人工采用边界，可施压真实宿主能力 | `tools/groiz` 的 Zio 应用与 Rust `grove-app` 分别验收，不能一条通过代替另一条 | 源码可见；本轮未运行 |
| 启动与隔离 | [launcher](https://github.com/use-zio/groiz/blob/main/tools/groiz)：可选 `ZIO_ROOT`／`ZIO_BIN`；优先同级 checkout，再子模块，二进制有独立选择 | 显式应用 roots、env、worker／解释器授权，候选不能自行扩大 | 固定子模块不等于开发运行固定版本；每次记录实际源码路径、二进制、profile、授权与制品 | 源码可见；本次建议 |

Native 宿主授权、浏览器能力和 OS worker 隔离不是一个安全域。GROIZ 的人类批准与治理不应被 Context 自动化或语言宏绕过；Zio 的发行也不应等待 GROIZ 全部演化功能完成。

## B. 九个语言模块：现状、取舍与下一步

### B1. REPL：从求值器入口到可探索的会话

- **问题**：初学者需要探索函数、修改程序、定位错误并继续，而不是只看到一次 eval 的返回值。
- **当前行为／例子**：`(println (+ 1 2 3))` 输出 `6`，本轮在现有 CLI 二进制观察到。CLI／help／结构化查询的承诺见[AI 交互设计](design/ai-language-interaction.md)与[特性矩阵](../feature-matrix.md)，不能据此宣称远程 restart 完成。AST 的环境会话和显式 VM 的编译执行路径必须分别说明。
- **理由**：交互式会话保留定义与来源，适合 Lisp 的渐进探索；显式 VM 合同则防止解释器回退掩盖编译差异。
- **收益与代价**：快速反馈，但状态依赖使示例不自包含；错误不代表副作用回滚。文档 Worker 的正常／求值错误保留会话，停止／超时／重置销毁会话；持久 Playground 与页内执行单元不能假定共享会话。
- **对比**：Common Lisp 的 condition/restart 允许在动态现场选择恢复，不等于“捕获错误后重跑源码”；Zio 的同步本地合同与未来跨调用恢复须分开。
- **下一项可验证工作**：W02 给出“查询函数→编辑→输出→制造未定义符号→修正继续”首课，并检查源码位置、会话重置和 AST／VM 入口；远程恢复单独进入原 AI 工作包。

### B2. 类型：动态值、对象类、协议与宿主类型分层

- **问题**：让用户知道一个值能做什么，同时不把 ZOS 类或 Rust 类型误当静态类型系统。
- **当前行为／例子**：[Value](../../langs/core/src/value.rs)是带标记的动态值：`Integer(i64)`、`Float(f64)`、集合、函数、对象、Buffer 等；源码中的 `Value::Integer` 是 Rust 表示，不是 Zio 类型声明语法。ZOS 类与 GF 是另一层分派机制。
- **理由**：动态值支持同像性与运行时扩展；宿主可以在边界检查值类别。
- **收益与代价**：库扩展自然，错误更晚出现；值类型、类、protocol、FFI handle 各有身份与生存期，不能混写成一套 nominal hierarchy。
- **对比**：Clojure [protocol](https://clojure.org/reference/protocols)按接收者类型提供一组方法，不等于 CLOS 风格任意参数位置的多分派；Rust `Send` 是宿主约束，不是 Zio 的语言类型。
- **下一项可验证工作**：L01 列 type 查询、equal/hash/identity、集合 key 与边界错误矩阵，覆盖镜像与 FFI；不先加静态检查器。

### B3. 数值塔：先确定数值合同，再扩大表示

- **问题**：让算术、比较、集合键和外语转换一致，避免教学示例在大整数处静默失真。
- **当前行为／例子**：目前以 i64／f64 为基础，不是完整数值塔。本轮 `(< 9007199254740993 9007199254740994)` 为 `true`，`(/ 7 2)` 为 `3`。`Value` 的浮点相等与哈希按位，整数／浮点属于不同变体；Numa dtype 不等于语言数值塔。
- **理由**：固定宽度值降低实现复杂度；精确整数比较避免先转 f64。
- **收益与代价**：简单且边界可测，但截断除法、溢出、正负零、NaN、`1`／`1.0` 必须明确；不能只改相等而破坏 hash key 合同。
- **对比**：与有精确比值／任意精度表示的 Lisp 路线相比，当前取舍是有限表示和更小实现面，不是数值语义更完整。原生 JS bridge 用 BigInt 保留超出 JS Number 安全整数范围的 i64，不意味着 Zio 已有 BigInt 数值类型。
- **下一项可验证工作**：L01 固定溢出、转换、除法、非有限值、比较与哈希矩阵；BigInt／Ratio／Complex 分别作为有迁移成本的候选决定。

### B4. FFI：四种消费路径，不用一个“支持 JS”覆盖全部

| 路径 | 当前资产／边界 | 接下来应证明 |
| --- | --- | --- |
| 出站调用外语库 | [QuickJS 实现](../../contribs/native/js/src/lib.rs)、[互操作样例](../../examples/interop/js.zio)；realm／opaque handles／callback／整数精度／Promise 值 | 一个真实第三方库在明确 profile 下安装、调用、报错、释放；不是只跑手写表达式 |
| 入站嵌入 | 宿主装配求值器、IoHost、预算和 native adapters | 实例隔离、值／句柄寿命、宿主错误、释放与重入合同 |
| 子进程程序 | 独立 OS 权限、可执行文件、argv/cwd/env 与通信协议 | 取消／超时／输出限制／退出码与授权；不冒充进程内零拷贝 FFI |
| 制品消费 | 模块、镜像、bundle／WASM 有不同格式与宿主需求 | 版本／ABI／资源需求与离开 checkout 的复现 |

- **问题与理由**：聚合其他语言的库比重写生态有效，但需要分别处理值模型、对象身份、错误、资源与授权。
- **当前行为／例子**：本轮现有二进制样例打印 `exact bigint: 9007199254740993`、`callback: 42`、`promise is a value: true`、`no process: true`。这是原生 QuickJS 样例，不是浏览器、Node/npm 或 Python/C ABI 验收；Promise 不隐式 await。
- **收益与代价**：受限 realm 与显式句柄可保持边界；跨堆 roots、回调、转换和成本需要单独合同。浏览器 JS 位于 Worker 环境，并不等同原生无宿主能力 realm。
- **对比**：进程隔离降低共享堆耦合但引入编码与 IPC；进程内调用减少通信层但使根集合、回调与宿主崩溃边界更紧。
- **下一项可验证工作**：F01 沿已有 engine-adapter 方向选择一个真实库 profile，固定整数／身份／回调／错误／释放／拒绝路径。未实现的语言适配器保持 Planned，不承诺同时支持所有语言。

### B5. ZOS：复用现有对象机制，不为 IO 建第二套对象系统

- **问题**：让类、实例、泛型函数与用户扩展能服务库协议，且不把完整 MOP 目标冒充现状。
- **当前行为／例子**：[GF](../../langs/core/src/zos/gf.rs)包含 specializer、方法 qualifier、适用方法选择与缓存；增加方法会清缓存。多参数方法选择是源码机制示例，不表示所有 CLOS／MOP 行为已实现。
- **理由**：把行为放在 generic function 上，便于在类型定义之外扩展操作，适合 IO backend。
- **收益与代价**：避免继承体系膨胀；代价是方法优先级、组合顺序、歧义和缓存失效必须有可观察合同。slot 更新、类重定义与旧实例身份也需明确。
- **对比**：Clojure protocol 的接收者扩展与 GF 的多参数选择不是同一机制；不把“有 protocol”写成完整 CLOS 等价。
- **下一项可验证工作**：L01 记录现有 subset，覆盖方法顺序／缓存／对象身份；I01/I02 选择可复用扩展点，在热路径解析一次句柄，不每次读字节都查 Context。

### B6. 错误处理：恢复现场与资源清理必须一致

- **问题**：诊断失败、选择恢复和释放资源是相邻但不同职责。
- **当前行为／例子**：[ReaderError／EvalError](../../langs/core/src/error.rs)承担读取与求值诊断；[特性矩阵](../feature-matrix.md)记录 AST／元循环／显式 VM 的同步 condition、handler、restart 与 cleanup 合同。本轮未运行这些合同，不能从历史“没有 finally”文字覆盖当前机制。
- **理由**：condition/restart 将错误报告与恢复策略分离；清理必须跨正常返回、非局部转移和失败保持一致。
- **收益与代价**：可恢复性强，但动态现场、错误优先级、清理失败及取消都要明确。暂停帧／远程恢复不由静止镜像或重跑代码自动提供。
- **对比**：[Common Lisp 条件系统](https://www.lispworks.com/documentation/HyperSpec/Body/09_a.htm)区分 condition、handler 与 restart；Zio 应明确采用的 subset，而非只用术语证明等价。
- **下一项可验证工作**：L01/I03 以当前 unwind/cleanup 合同为基线，定义主体错误加 finalizer 错误的保留顺序；Task 取消是独立控制路径，完整 effect system 不是 IO 前置。

### B7. IO：文本宿主接口不是流，也不是完整能力系统

- **问题**：同一语言在 native／memory／browser／WASI 下访问外界，需要可替换接口和真实授权边界。
- **当前行为／例子**：[IoHost](../../langs/core/src/io.rs)提供 print/println/read_line/current_dir/read_file/write_file/file_exists/canonicalize_path/is_directory；文件数据为 String／全文件读写。BufferIoHost 已有内存文本文件表、输入队列与输出缓冲，应复用；它尚不是 byte stream 或带 Task／clock 的完整 Memory backend。
- **理由**：集中宿主接口使嵌入和捕获输出简单；[harness](../../langs/core/src/harness.rs)对读写位门控，lookup 由 substrate 决定，Network／ProcessSpawn／JsEngine 在相应装配边界处理。
- **收益与代价**：有可复用接口，但单一文本 surface 不覆盖短读／短写、EOF、UTF-8 边界、Port／Scope；能力位不证明路径、DNS、进程参数政策已完备。本轮不据此判定未经复现的漏洞。
- **对比**：Racket 的 [custodian](https://docs.racket-lang.org/reference/custodians.html)提供资源管理视角；Port 的端点职责、Scope 的关闭职责与能力授权职责应分开。Rust 的确定性释放可作资源机制参考，不能替代 Zio 非局部控制合同。
- **下一项可验证工作**：I01→I02→I03：先映射全部调用者与权限，再用 Native/Memory 同一语料验证 byte／UTF-8，最后接 Scope。详见 IO 评审；不按附件目录机械搬代码。

### B8. 异步：取消检查点不等于语言 Task

- **问题**：并发执行、等待与取消要有父子生命周期和 Context 捕获，不能只是线程中执行闭包。
- **当前行为／例子**：特性矩阵标记 `future-call` 是同步占位；harness 有预算／deadline／协作取消检查点。MCP 宿主线程不等于语言任务调度器。`Value` 仍受 NativeFn、Env、对象和 VM binding cells 的 !Send/!Sync 约束。
- **理由**：隔离 VM 可减少共享可变求值状态，但传输值、roots 和资源归属仍须设计。
- **收益与代价**：可从消息边界约束权限和状态；代价是编码／复制与支持值子集。不能给任意捕获闭包加线程池就宣称安全并发，也不能把阻塞调用包装称为 evented IO。
- **对比**：Rust `Send` 只能约束宿主表示，不能决定 Zio Task 的语言语义；线程调度与事件循环有不同阻塞行为，应按 profile 声明。
- **下一项可验证工作**：A01 在 I03 和 roots/owner 合同之后固定任务状态、等待错误、取消传播、创建时权限快照、父 Scope 关闭顺序；阻塞 native 调用的取消限制单列。

### B9. GC：稳定长会话的门槛，不是外部资源清理的别名

- **问题**：REPL、嵌入和 GROIZ 长期运行不能因闭包环持续增长。
- **当前行为／例子**：[ADR-015](design/adrs.md)记录 `(def f (fn [] f))` 可构成 Env→Function→Env 的 Arc 环；VM binding cells 和 FFI callback／host handles 带来额外 roots。本轮未跑该测试，不把 VM 存在当修复证据。
- **理由**：引用计数为无环数据提供简单生存管理；循环闭包和跨堆引用则需要完整存活图。
- **收益与代价**：当前机制容易嵌入，但长期会话有已知风险。全局 Weak Env 会破坏逃逸闭包，Drop／Scope 只管确定性外部资源，不能充当堆环回收。
- **对比**：自动堆回收决定对象何时不再可达，结构化资源管理决定句柄何时必须关闭；两者可互补，不能互相替代。
- **下一项可验证工作**：R01 固定 Env／closure／ZOS／VM／镜像／FFI roots 与 owner 图，证明循环可回收且逃逸闭包、回调仍可用；用重复会话资源曲线验证，不以 GC 名称或单次退出作为通过。

## C. 文档与生态：先让一个人走完，再扩展覆盖

目标顶层栏目是**主页、文档、设计、生态**。主页讲语言定位与首个可运行例子；文档解决“怎么做”；设计解释“为什么、代价是什么”；生态说明“用什么、在哪个宿主可用”。完整布局、三条学习路径与两篇示范选题见[网站评审](specs/2026-11-02-language-docs-site-review.md)。

设计文档必须把实现事实、已采纳决定和提案分栏；一个新手应先运行成功，再读对象／执行关系图和具名语言机制比较。每个模块都提供当前 reference、源码、合同和下一步阅读，不用一篇愿景代替可查询参考。

生态第一闭环是“安装→建项目→依赖→测试→打包→离开 checkout 运行→被第二项目消费”。`require` 不是包管理，库目录存在不是可独立安装。项目／锁定依赖可以与 IO 并行；GC 不是静态文档发布的前置，却是长会话稳定性的门槛。现有 L02、自举、镜像、JS 成果继续复用，不从零重排。

## D. 本轮运行记录与限制（2026-11-02）

在当前 `zio/` checkout 使用已有 `target/debug/zio-cli`，**未构建语言源码**：

```sh
printf '(println (+ 1 2 3))\n(println (< 9007199254740993 9007199254740994))\n(println (/ 7 2))\n' | ./target/debug/zio-cli -
./target/debug/zio-cli --lib-dir . examples/interop/js.zio
```

第一条输出为 `6`、`true`、`3` 三行。第二条完整输出：

```text
Math.max: 9
exact bigint: 9007199254740993
mutated x: 10
whole object x: 7
after bump: 2
callback: 42
promise is a value: true
no process: true
js interop done
```

这两条 CLI 命令只证明现有本地二进制的两个路径，没有证明源码与二进制一致。评审阶段未运行全测试；后续提交前门禁的实际失败另列于下方。未运行 GROIZ、WASI 或真实浏览器语言执行。站点构建与文档展示只证明本轮文档发布，不提升运行时能力状态。性能未测量，不提供吞吐或“零开销”结论。

文档发布验证（本轮，不是运行时全验收）：

- 按现有 lockfile 执行 `bun install --frozen-lockfile`；首次下载超时，带 verbose 的重试成功，没有添加依赖。
- `bun run build` 被系统 Node `v22.22.3` 拒绝，当前 Astro 要求 `>=22.23.4`。改用已有 Bun 运行同一脚本 `bun run --bun build` 成功：Astro 生成 107 页，Pagefind 索引 107 页。保留的大 chunk 与中文 stemming 提示不作为语言性能结论。
- 通过 `bun run --bun preview -- --port 4321` 提供静态页；Chromium 打开本评审、生态路线、IO 评审和站点评审四页，核对正文／表格与站内链接。四页在 1440px 检查无整页横向溢出；页面中的架构与依赖图生成 SVG。收集到的 58 个 docs/book/blog 深链全部返回成功。
- 只验证评审文档展示，不等于 W01/W02 四栏目、移动端／双主题与交互练习已经实施或验收。浏览器截图是临时检查证据，不作为仓库长期依赖。

提交前检查补记（同日，仅文档变更，未修运行时）：

- `RUST_MIN_STACK=134217728 cargo test --workspace` 失败于 `sidecar_spawns_python_and_reads_a_frame`，未收到预期 frame。该未修改测试的 `contribs/native/host/tests/sidecar_probe.rs:24` 引用硬编码 `/Volumes/Data/Projects/zio/.../mock-agent-cli.py`；不能将此前已通过的子套件概括为全 workspace 通过。
- 独立运行 `cargo fmt --all -- --check` 失败，指出当前多个 Rust 文件已有格式差异；未执行写入式格式化。
- 按当前 `.github/workflows/ci.yml` 的 allow 列表运行 Clippy，失败于未修改的 `langs/core/src/observer.rs:382`：`Result<_, ()>` 触发 `clippy::result_unit_err`。未通过额外 allow 掩盖失败。
- 刷新当前 checkout 图索引并执行 `detect_changes`；索引明确排除 `docs/`，以 HEAD 为基线的空报告不能证明文档无影响。提交范围另以四份文档的暂存差异、链接与站点构建核验，不声称图已覆盖新增文档。

## 历史评审（2026-10-15，非当前能力声明）

以下原文基线为 `acdbd48cca70cac6301172442a101a61623b8134`，保留当时建议、风险与回执。其中尚缺机制的描述须按当前源码与特性矩阵重新判定，尤其错误清理、harness／MCP 与 JS；历史工具索引、页数、截图和成功检查均不是本轮结果。

## 1. 评审结论

Zio 已经有语言生态的骨架：Rust 引导、Zio reader/evaluator/compiler、字节码 VM、分阶段自举、运行时镜像、应用打包、宿主边界、格式化、语言服务和库。后续应围绕一个问题收敛：**同一个项目，如何在不同执行入口和目标上保持可预测的语义，并完成编写、测试、依赖安装、构建和发布？**

保留“语义独立的通用 Lisp、同像性、交互式开发、核心机制加 Zio 库”的方向。脚本、CLI、嵌入仍是生态闭环的样板；根据用户补充，Agent 查询、编译试验和恢复执行也作为首批用户旅程，不再仅安排成基础完成后的消费者。AI 能力复用语言机制，语言本身保持通用。

最大缺口是语义决策收敛、长会话运行时、项目与包管理、完整发行以及工具间的一致分析。继续增加语法、引擎和高级库，会放大这些基础缺口。机器码 AOT、JIT、完整 MOP 可以在有明确需求和测量后进入主线。

## 2. 当前资产与实际边界

| 领域 | 当前可核对资产 | 尚不能据此推出的结论 |
| --- | --- | --- |
| 语言前端 | [语言参考](../../book/language-reference.md)、Rust reader、`SyntaxNode`、Zio reader/expander；[三执行面合同](../../langs/core/tests/toolchain_contract.rs) | reader、宏、LSP、Tree-sitter 已有完整统一语义 |
| 编译器 | [Zio compiler](../../langs/core/assets/compiler/compiler.zio)、[analyzer](../../langs/core/assets/compiler/analyze.zio)、[自举合同](../../langs/core/tests/self_hosting.rs)；L02 记录 Stage 1/2/3 规范制品一致 | 整个运行时已用 Zio 实现、所有宏阶段完全等价、已有机器码后端或性能优势 |
| 执行器 | [AST evaluator](../../langs/core/src/eval.rs)、[元循环入口](../../langs/core/src/interpreter.rs)、[字节码 VM](../../langs/core/src/bytecode.rs) | 切到 VM 自动获得线程安全、GC 或并行能力 |
| 镜像 | [save/restore/wire](../../langs/core/src/image/mod.rs)、[镜像合同](../../langs/core/tests/image_contract.rs)；M00–M02 有历史验收记录 | 任意宿主资源、活动调用栈、JS heap 都能序列化；恢复等于恢复权限 |
| 应用制品 | [共享 bundle](../../langs/core/src/bundle.rs)、[CLI builder](../../langs/cli/src/bundle.rs)、[制品合同](../../langs/cli/tests/bundle_contract.rs)；A00–A02 有历史证据 | native 是机器码 AOT；浏览器包已离线自包含；WASI 构建不需要开发工具 |
| 互操作 | [原生 QuickJS](../../contribs/native/js/src/lib.rs)、[JS 库](../../libs/interop/js.zio)、浏览器 bridge；J00 有验收记录 | 原生/浏览器 × AST/compiled 四组合一致；Rust/Python/Go 适配器、inline、`#tag` 外部源码块已完成 |
| 开发工具 | [formatter](../../langs/core/src/fmt.rs)、[LSP](../../contribs/language-server/src/main.rs)、[静态分析](../../contribs/language-server/src/analysis.rs)、[Tree-sitter](../../contribs/tree-sitter-zio/grammar.js)、编辑器插件 | LSP 已复用编译器全部名称/宏解析；已有 debugger、profiler 和项目系统 |
| 库与发行 | `libs/std`、Rill、Numa、Loom、learning；[安装器](../../tools/install.sh)、[发布流水线](../../.github/workflows/release.yml) | 库已独立版本化、包管理器已交付、所有平台均已运行验收、完整开发发行已完成 |

状态细节见[旧工具链计划的工作包证据](plans/2026-10-11-zio-language-toolchain.md)。A01 明确记录 Node 实际 WASM 路径与真实浏览器验收的区别，不能把前者升级为 DOM/浏览器完整验收。A02 当前把每个 payload 编进 WASI runtime，涉及逐应用 Rust 构建；这与最终发行要求的“用户构建 Zio 应用不需要 Rust”仍有距离。

## 3. 应保留的设计

1. **语言语义独立于宿主。** Rust 承担值、执行机制和可信能力，Zio 表达前端与库。自举是可维护性与可扩展性的证据，性能须另测。
2. **以可观察合同约束多实现。** fresh context 比较值类别、错误类别/载荷、来源位置和副作用，比只比较打印结果可靠。继续维护显式 VM 验证，避免 AST 回退掩盖差异。
3. **静态制品与动态能力共同存在。** 脚本、编译模块、镜像和应用有不同用途；保留 eval/动态加载时，依赖和能力必须进入 manifest。
4. **授权由宿主决定。** 模块加载、I/O、引擎、镜像恢复都应通过显式授权；包声明需求不能自行取得权限。
5. **四层职责清楚。** `langs/`、`libs/`、`contribs/`、`apps/` 保留。ZOS 是已采纳的核心方向；应明确最小对象机制与可选扩展，而不是在本次评审中擅自移走对象系统。

## 4. 优先解决的设计问题

### 4.1 名称与控制流的意外行为

[语言参考](../../book/language-reference.md)已诚实记录以下现状，但“实现有合同”与“适合长期冻结”是两件事：

| 现状 | 长期代价 | 建议方向（待采纳） |
| --- | --- | --- |
| `let` 与 `let*` 均顺序绑定，`loop` initializer 在外层求值 | 相似外观却有不同可见范围 | 保留顺序 `let`，将 `let*` 明确为兼容别名；单独规范循环初始化 |
| `set!` 找不到绑定时创建当前绑定 | 拼写错误变成新状态，静态工具难发现 | 新语言版本中拒绝未声明赋值，`def` 负责创建 |
| `require :as` 仍默认导入全部 exports；alias 是 map | 名称碰撞、示例容易误用 `alias/name` | 新版本显式 `:refer`，真正 namespace alias 单独提案 |
| 多个匹配 catch 由源码最后一个优先；没有 finally | 阅读次序与行为不一致，资源清理无法表达为统一合同 | 结构化错误、首个匹配、明确清理机制及错误覆盖规则 |
| `and/or` 特殊形式与同名函数语义不同 | 间接调用会丢失短路及部分返回值语义 | 规范为语法操作；同名函数兼容期提示，提供名称清楚的严格函数 |

这些变更都可能破坏既有程序，必须有版本边界、旧语义语料、lint/迁移说明，再同步 AST、元循环、compiler、LSP 和文档，不能作为零散“修 bug”静默改变。

### 4.2 同像性需要补齐阶段与绑定模型

现有过程宏接收 datum；`syntax-rules` 只覆盖部分卫生行为，自由标识符仍在调用点按名解析。AST 遇调用时展开，编译入口在编译阶段展开，依赖运行时局部捕获的宏不能直接搬到编译期。这些是语言设计边界。

建议：保留 datum 宏作为显式高级入口；逐步建立有词法绑定身份和来源链的 syntax object，定义 definition-site/use-site、展开阶段导入、编译缓存输入、宏执行能力。编辑器不因打开文件就执行任意宏。先做跨模块宏的最小闭环，再讨论更复杂 reader 扩展与外语 tagged source block。

README 的“没有特殊形式不可用宏替代”比[哲学文档](../../blog/language-philosophy.md)当前论述更强；后者已经正确说明宏依赖最小求值、绑定和控制原语，应统一措辞。

### 4.3 数值、等价、集合和对象身份需一起决定

[Value 的相等与哈希](../../langs/core/src/value.rs)按值类别区分整数/浮点，浮点使用 bits；buffer/function/channel 等有身份语义。集合字面量展开成 map-backed `set`。这些选择会影响字典键、集合、镜像去重、FFI 和未来优化。

应建立一张规范矩阵：`nil`/空列表、`1`/`1.0`、正负零、NaN、list/vector、对象、buffer、循环图分别如何比较、排序、打印和作为 key。不要为了让 `1 = 1.0` 看起来方便而破坏 equal/hash 合同。数值 v1 可以维持 i64/f64 和截断除法，但需统一溢出、转换和非有限数规则。独立 Set 类型与 BigInt 都应由需求决定是否进入第一稳定版。

ZOS 还需明确 slot 更新是共享身份变异还是复制返回、类重定义的旧实例行为、方法缓存失效、protocol 与 generic function 的关系。当前 accessor/initarg 元数据不等于完整 accessor/initarg 行为。

### 4.4 VM 出现后，应重新打开 GC 与并发决策

[ADR-014/015](design/adrs.md)把并发和内存方案推迟到 VM 阶段；现在 VM 已存在。[Closure](../../langs/core/src/bytecode.rs)仍捕获 `Rc<RefCell<BindingCell>>`，函数保留 `Arc<Env>`，所以“已有 VM”不能解除 !Send 与环引用问题。纯 `Weak<Env>` 会让逃逸闭包失效，不能直接作为等价 GC 替代。

建议先做 VM/宿主/FFI roots 清单和可追踪堆原型，验证闭包、ZOS、宏、镜像及宿主句柄共同存活与释放。并发第一步采用隔离 VM 与可传递消息子集，定义复制/编码、错误、取消、任务退出和资源关闭；不要直接发送任意 Value，也不先把所有 Env 加锁。该建议会细化 ADR-014，须另行评审，不能当作已采纳新模型。

另有一处实现与原则的张力：README 声称无 thread-local 全局可变状态，而 `bytecode.rs` 已有编译来源/绑定登记的 thread-local 状态。应明确它们是可证明隔离的机制缓存，还是应迁入 context；验证同线程多 context、重入、异常清理和释放。不把这项发现直接判为行为 bug。

### 4.5 生态缺少项目和依赖的统一模型

现有 `require` 解决模块加载，不能替代包管理。模块、发布包、源码项目、锁定依赖图、目标 profile 和制品应是不同概念。建议先支持 path/git 包源及不可变内容摘要、锁文件、离线缓存和确定性解析，再建设公共 registry。

包版本、语言版本、bytecode/image 格式、标准库 API、宿主 ABI 需分开协商。`zio test/check/build/doc` 应读取同一项目模型。源码、宏输入、引擎、目标、编译器和授权配置进入构建缓存键；禁止以本地 PATH、绝对路径或未声明网络访问作为隐藏输入。

### 4.6 工具应消费统一语义信息

LSP 当前具有独立的 token/tree、scope、binding 和 import 分析代码。它不必执行编译器才能工作，但名字解析、模块导出、诊断类别和 source provenance 应有共享合同。否则语言每次改名或加语法都需要多处手工同步。

建议建立无副作用分析接口，供 compiler、LSP、lint、doc、debugger 使用；格式化继续保留注释与原 token。先交付补全/跳转/引用/诊断和 REPL 中断/堆栈，再做断点、单步、变量检查、CPU/分配分析。

## 5. 文档与计划中的冲突

| 冲突 | 处置建议 |
| --- | --- |
| README 旧 Phase 估时与新工作包并存 | 旧章节保留历史性质；当前排期只从验收状态生成 |
| 语言参考开头仍称镜像/原生 JS/WASI 为规划，后文已有这些入口 | 按工作包和实际目标逐项更新概述，保留 Experimental 标记 |
| 特性矩阵前言与部分具体行状态不一致 | 前言引用具体行，不重复维护第二套完成结论 |
| README“所有特殊形式可由宏替代”与哲学文档不一致 | 采用哲学文档的最小原语论述 |
| “所有可变状态显式”与 compiler thread-local 实现存在张力 | RFC 说明允许的机制缓存及隔离条件，或迁入显式 context |
| A01 的部分完成勾选强于其真实浏览器证据 | 将引擎验收、浏览器行为验收、离线自包含分别记录 |

本次只新增评审/决策/路线图及入口链接，不批量重写历史状态。建议在路线图 R0 中集中核对，防止用这份评审替代权威能力矩阵。

## 6. 调研范围与限制

GitNexus 已绑定 `zio`，由落后 32 commits 的索引刷新至上述评审基线，完成概念 query、`Closure`/编译入口 context 与文档 impact。刷新结果为 5,346 nodes、15,222 edges、409 flows；图分析报告入口/分支覆盖上限和部分跨语言解析缺口，因此空调用集不视为无影响。

修改范围只有文档和图表。`docs/roadmap.md` upstream 为 MEDIUM：34 个受影响节点，直接引用为 README/架构文档，图中无运行流程归属；README 为 UNKNOWN，已补查文本引用，并保留原链接和章节。新增文档尚无既有图节点，不能给出“零影响”保证。后续涉及语言实现时，必须重新对实际目标符号运行 impact。

本评审不对第三方工具版本、最新行业方案或外部性能做结论。运行时合同、真实浏览器/WASI/平台行为仍须在各工作包中执行验收；文档和图表检查不替代它们。

## 7. 首轮评审验证（AI 补充前的记录）

- 新增三份 Markdown 的 41 个本地链接均可定位；`git diff --check` 通过。
- 站点 `bun run build` 成功生成 85 页；这只验证文档构建，不代表语言能力验收。
- 交互式决策图为 architecture 类型的主题树，连线只表达父子主题归属，端点已完整表达关系，因此省略重复的边标签。图表通过 showcase 的 9 项检查，0 errors、0 warnings；制品回执（历史 receipt 文件未随仓库保存）记录规范/HTML 的 SHA-256 和字节数。
- 真实 Chrome 在 1440×900、1600×1000、1920×1080、2048×1320 均无页面溢出；已目视检查最小尺寸浅色与最大尺寸深色截图。截图与浏览器检查原始回执保存在本次工作环境的 `/tmp/zio-design-visual-evidence/`，不作为永久仓库依赖。
- 使用临时 Git index 将五个新文档/图表源文件与两个已跟踪入口文件共同纳入 `detect-changes --scope all --limit 10000`；返回 7 files、3 个既有文档 section、0 affected processes、LOW。没有改动实际暂存区。新增文件尚无旧图符号，零流程不证明新内容无影响；新增链接与内容另做人工核对，本次没有语言实现变更。

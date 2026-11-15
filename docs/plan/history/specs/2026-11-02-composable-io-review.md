# Zio 可组合 IO：现状映射与提案评审

日期：2026-11-02。状态：**Proposal / 审计与建议，未改变语言语义**。

这是用户 IO 参考方案的适配评审与后续 RFC 输入，**不是可直接照搬实现的最终协议规格**。本次只交付文档。概念名 Context、ByteReader、Port、Scope、Task 表示待定职责，不宣称对应语言 API 已存在；不在此发明 Result wire schema 或冻结函数签名。

关联：[架构评审](../language-ecosystem-review.md)、[路线与多 agent 分工](../ecosystem-roadmap.md)、[现行能力矩阵](../../feature-matrix.md)、[语言参考](../../../book/language-reference.md)。

## 1. 结论与首批边界

保留“Explicit at the Core, Flexible at the Language Level, Composable by Design, Capability-Safe by Default”作为评审原则；其中 capability-safe 是目标，需要宿主拒绝路径证据，不是给一个 map 命名 Context 就能获得的性质。

优先收敛语义合同和调用者映射，以 Native/Memory 的首个可执行对照约束抽象，然后接资源与任务。不要先创建附件的全部目录／接口，再等待后端验证。Allocator、词法环境、镜像状态不塞进统一 IO 大对象。

首批不要求完整代数效应、evented scheduler、完整网络／进程栈、复杂反压、分布式 IO、Remote Context／跨进程 capability RPC 或复杂零拷贝。现有 observer／native interception 不等于完整 effect handler。

## 2. 从实际实现迁移：保留、改造、新增

证据级别沿用架构评审：以下为源码可见或既有合同，本轮未运行 IO 一致性／安全／并发测试。

| 现有位置与机制 | 保留 | 改造／新增建议 | 依赖 | 行为验收 |
| --- | --- | --- | --- | --- |
| `langs/core/src/eval.rs` 的求值 context；Env／模块注册与执行器 | 语言求值、词法作用域、来源和模块职责 | 执行环境／能力组合独立建模，不把 EvalContext 改成系统功能总表 | P00、L01 | 同线程多 context、嵌套与异常恢复不串状态 |
| `langs/core/src/io.rs` 的 IoHost／StdIoHost／BufferIoHost | stdout／stdin、文本文件 API、内存文本文件表、输入队列／输出捕获 | byte 传输在其下方或旁边演进；列出并迁移全部调用者，再移除被替代接口 | I01、I02 | 现有脚本无未经评估的破坏；短读与全文件读取不可混淆 |
| `langs/core/src/harness.rs` 的 CapabilitySet／CapabilityEnforcingIoHost | 宿主装配与拒绝错误、预算控制 | 独立能力句柄与组合、冲突、派生和降权合同 | 宿主 grants／L01 | 缺失、重复、显式替换、移除与越权均有明确结果 |
| native adapters／CLI grants | 授权来自可信宿主；未装配能力不可凭名字取得 | FS／network／process／environment 逐项政策与受限实现 | I01；各 adapter 独立规格 | 路径、实际地址、可执行程序与环境变量拒绝路径 |
| ZOS generic function／protocol | 既有对象机制与扩展模型 | byte／Port 的语言扩展点，热路径可直接调用解析后的句柄 | L01 对象合同 | 自定义 reader 与内建 reader 可用同一语料；缓存失效正确 |
| 同步 condition／restart／cleanup 合同 | 已有非局部转移和清理优先级 | Scope／外部资源 owner／close 失败与取消合同 | I03；L01 错误合同 | 正常、异常、取消、逆序 finalizer 与双重关闭 |
| budget／deadline／cancel 检查点 | 协作取消与可观察诊断 | Task 生命周期、父子关系、创建时 Context、scheduler | I03、R01 roots/owner | 等待时取消可达，阻塞调用限制显式；资源释放前子任务退出 |
| `Value`／Env／VM binding cells／FFI handles | 现有身份、引用图与镜像行为作为迁移语料 | 根集合、生存期与可传输消息子集独立规格 | R01、A01、F01 | 逃逸闭包有效、环可回收；不能任意跨线程搬运 Value |
| WASM Worker／WASI host | 各自平台 adapter 与缺能力错误 | 分开的 profile 表，不假装与 Native 完全等价 | I02／A01 的平台合同 | 不支持的 FS／process 等明确拒绝，不模拟成功 |

### 当前 IoHost 的实际 API 清单

源码入口：[IoHost](../../../langs/core/src/io.rs)。`print`、`println`、`read_line`、`current_dir`、`read_file`、`write_file`、`file_exists`、`canonicalize_path`、`is_directory`。`read_file`／`write_file` 使用字符串，不提供 byte 流、短写／EOF、文件句柄所有权或 Scope。

[harness](../../../langs/core/src/harness.rs)分别 gate FileRead／FileWrite；lookup 透传到 substrate。Network／ProcessSpawn／JsEngine 不在 IoHost 方法表中，由对应装配边界约束。这个事实既不能被扩写为“所有安全策略已完成”，也不能未经端到端证据就定性成漏洞。BufferIoHost 已有 `HashMap<String, String>` 内存文件表、输入队列、输出缓冲及虚拟路径处理，应在此演进；缺口是 byte 端点／Scope／clock／Task，不是从零新建一个内存文件系统。

## 3. 分层与 Context 合同建议

下表是**目标职责**，不是已实现架构图。

| 层 | 负责 | 不负责 |
| --- | --- | --- |
| 语言便利层 | 动态绑定与宏、友好文本调用 | 创造宿主权限、隐藏错误／取消 |
| IO 抽象 | byte 读写、Port 端点、UTF-8、缓冲 | 决定 OS 授权、拥有所有调度服务 |
| Runtime services | Task／scheduler／cancellation／clock | 被误认为 FS 或 network 授权 |
| IO capabilities | 宿主授予的 FS／network／process／terminal／environment 句柄 | 自动暴露整个宿主或全环境变量 |
| Resource | 外部资源 owner、Scope、finalizer | 代替堆 GC 或凭名字延长对象寿命 |
| Backend | Native／Memory／browser／WASI 的实际操作 | 假装缺失平台能力可用 |

Context 是这些依赖的组合视图，不等于词法 Env、镜像、allocator 或全局进程服务。

1. **创建／查询**：缺能力显式失败；标识、查找时机和错误类别由 I01 规格确定。外部输入不能伪造可信句柄。
2. **组合**：不同能力可组合；重复能力默认冲突，不静默覆盖；资源只共享引用，不复制／重开底层资源。相同句柄重复时是否允许幂等合并也须明确，不能由实现偶然决定。
3. **派生**：增加、替换、限制、移除分开；替换显式；原 context 不变。派生最多使用调用者已获授权，不能从裸 native 全局对象恢复更大 grant。
4. **动态绑定**：底层显式传依赖；语言便利层允许嵌套、异常退出恢复。当前线程 ambient 状态不是 Task 的授权源。
5. **任务捕获**：创建时捕获受限能力与生命周期，而不是执行时读线程变量；父级之后扩大绑定不影响子任务。共享 capability 状态与不可变授权视图也要分清，不能把“快照”理解为复制文件句柄／文件系统。
6. **生命周期**：组合本身不决定底层资源 owner。Scope／Task／宿主句柄的所有权必须在关闭合同中说明，避免派生 context 提前关闭共享资源。
7. **热路径**：在操作边界解析依赖，再持有 reader/writer 句柄；不要逐字节查 map／动态变量。实际复杂度和分派成本要测量，不预先声称零开销。

## 4. byte、Port、UTF-8 与 Buffer 的待定语义

保留字节作为底层传输单位。Port 是有输入、输出或双向能力的端点，不要求所有 Port 同时读写。文本适配器在 byte 之上，首批 UTF-8；UTF-16、BOM 和换行政策可扩展但需显式说明。Buffer 先复用容量、明确切片／可变视图生存期；避免逐次分配，复杂零拷贝留待测量。

I02 必须在独立协议规格中选择公开签名和紧凑内部表示，逐项冻结以下可观察结果；本评审不把附件的 map Result 记法当现行语言语法。

| 边界 | 后续必须回答 | 最小验收 |
| --- | --- | --- |
| 部分读取 | 返回多少字节、无进展／等待／错误怎么区分 | 强制每次仅返回少量字节，调用者仍能组装原始数据 |
| EOF／空请求 | 零长度请求不等于 EOF；空文件与结束状态区别 | 空请求不消费数据；读到真实结束有明确状态 |
| 部分写入 | 完成计数、重试边界、已写入后错误如何保留 | 短写循环不丢字节、不重复；错误不声称全部成功 |
| UTF-8 | 跨块字节、非法序列、EOF 截断、BOM／换行策略 | 同一字符拆块只解码一次；非法／截断按指定错误政策处理 |
| flush | 用户缓冲排出与持久落盘不是同一个保证 | 注入 flush 失败，不吞错误、不宣称 fsync |
| close／半关闭 | 重复关闭、关闭失败、双工读写半关闭、并发操作 | 不重复释放；写侧关闭不隐式伪造读 EOF |
| Buffer | offset/length 边界、别名、重用与未完成操作的借用 | 非法范围拒绝；未完成操作不看到被复用覆盖的数据 |
| 并发访问 | writer 原子性、多个 task 的序列化与阻塞行为 | 明确保证到字节／消息还是调用层，不假定整个文件写原子 |

## 5. Scope、错误与 Task：先定义退出顺序

Scope 确定性关闭外部资源；GC 判断堆对象是否存活。二者互补，不能用全局 Weak Env、Drop 或 Scope 掩盖闭包环泄漏。

建议资源只在获取成功后登记，finalizer 逆序执行；正常返回、condition 的非局部转移、错误与取消都走同一 owner 合同。以现有 unwind/cleanup 的错误优先级为基线，再定义主体错误与一个／多个 close 失败如何并存；不能由宏任意覆盖原错误。重复关闭可安全观察，但不得重复释放底层资源。

目标退出顺序：停止接收子任务 → 按策略取消并等待子任务 → 清理资源 → 返回或保留退出诊断。若 native 阻塞调用不能立即取消，需要明确等待／超时政策，不能一边关闭句柄一边让任务继续访问。

A01 必须先固定：Task 状态转移、await/join 区别或是否需要两者、错误传播、取消原因、父子关系、作用域退出、脱离任务是否允许、Context 捕获。`future-call` 同步占位和宿主线程不是它的实现。当前 Value !Send/!Sync 使“任意捕获闭包直接在线程池运行”不可作为默认方案；先固定隔离 VM 与可传输值子集、消息编码／复制和 roots/owner，再做 scheduler。Threaded 首批可行性与 Inline 测试模型都由后续规格验证，Evented 非首批依赖。

拟议 `with-context`／`with-open`／`with-scope`／`with-cancellation` 仅为语言便利层候选名称；必须展示展开、错误与取消语义，不建立第二对象系统或把它们写成当前可执行示例。

## 6. 平台与安全验收矩阵

| Profile | 现有可复用基础 | 首批建议 | 不可推导 |
| --- | --- | --- | --- |
| Native | StdIoHost、宿主 adapters、grants、QuickJS | byte FS／terminal 与真实文件错误 | 有 native 不等于所有 OS 都支持或网络栈完整 |
| Memory | BufferIoHost 的内存文本文件表、输入队列与输出缓冲 | 复用文件存储，增加 byte reader/writer 与确定性故障；VirtualClock 待 task/clock 合同 | BufferIoHost 已是带资源／调度服务的全功能 Memory backend |
| Browser WASM | 文档 Worker、browser JS bridge | portable byte/text 练习与明确缺能力 | Worker 是安全沙箱、等同 Node 或 WASI |
| WASI | 现有入口与制品合同 | 明确宿主提供的 filesystem／clock 等能力 | 与浏览器共用一份平台承诺或天然有线程 |

Native/Memory 在抽象阶段就应跑相同语料，比较字节、错误类别和资源状态，不要求错误消息逐字一致。Mock 是故障注入工具，不用来替代真实 Native 路径的证据。

| 安全边界 | 必须覆盖的拒绝／竞态场景 |
| --- | --- |
| 文件 | canonical path、`..`、符号链接逃逸、检查与使用之间的 TOCTOU；不靠字符串前缀判根目录 |
| 网络 | DNS 结果和实际连接地址都受限制，重解析／重定向不可绕过；无能力拒绝 |
| 进程 | executable、argv、cwd、env 分别控制；调用者不能通过其中任一项换执行目标或扩大权限 |
| 环境 | 显式名称白名单，不自动暴露完整宿主环境；日志不得泄露秘密 |
| Context／Task | 伪造能力、派生越权、嵌套恢复、父级后续授权变化、跨任务 ambient 泄漏 |
| 资源／宿主 | stale handle、双重关闭、关闭后操作、子任务访问已释放资源、FFI callback 生命周期 |

这些是后续安全测试要求，不是本轮已确认漏洞清单。GROIZ launcher 的授权与 OS worker 隔离仍保留；语言 context map 不成为授权根。

## 7. IO 参考附件 17 类覆盖表

| #／参考主题 | 映射与本次处理 | 状态／后续落点 |
| --- | --- | --- |
| 1 原则 | 显式、组合、capability、byte、资源、async、跨平台；§1–6 校正到实际边界 | 本次建议；不能预先承诺零开销 |
| 2 分层 | 语言便利、IO 抽象、服务、能力、资源、backend；§3 职责表 | 后续独立规格 I01–A01 |
| 3 Context | 创建／冲突／显式替换／派生增删／嵌套绑定／任务传播；§3 | 现有求值 context 保留；新增组合合同 I01 |
| 4 能力授权 | FS／network／process／environment；§2、§6 | 现有 grants 复用；完整政策逐 adapter 规格 |
| 5 数据协议 | Reader／Writer／Port／UTF-8／Buffer、短读写／EOF／错误／flush／close；§4 | I02 独立协议，不冻结附件 Result schema |
| 6 资源 | Scope／逆序 finalizer／异常取消／close 失败；§5 | 现有 cleanup 保留；I03 |
| 7 Task | 状态／等待／错误／父子取消／scheduler／阻塞；§5 | A01 前置 roots／传输子集；Evented 不属首批 |
| 8 Backend | Native／Memory 优先；browser／WASI 分列；§6 | 现有接口复用；平台行为分别验收 |
| 9 Lisp／ZOS | 复用 GF／protocol，四个拟议宏；§2、§5 | 后续语言整合，不新建对象系统 |
| 10 Effects | future handler 可解释能力操作，不是底层唯一通道 | 明确不属首批；observer 不冒充 effects |
| 11 模块组织 | 沿现有 core／libs／contribs 分层 | 不为目录建议搬迁无关代码 |
| 12 分阶段 | 调用者→Context→byte/Native/Memory→Scope→Task→消费者 | 每阶段保持构建／运行；见 §8 |
| 13 测试 | Context／IO／资源／backend／安全 | 分层可观察行为；§3–6、§8 |
| 14 性能 | 批量、复用、查找／分派／并发 IO | 路线记录工作负载、分配／复制、吞吐／延迟；未测不填数 |
| 15 非首批 | effects、完整网络进程栈、反压、分布式／remote capability、复杂零拷贝 | 明确排除，不作为隐含前置 |
| 16 最终性质 | 可组合不越权、byte/text 分层、Native/Memory 同协议、任务资源正确、迁移不退化 | 后续阶段退出证据，不是本轮完成声明 |
| 17 执行报告 | 审计→保留／改造／新增→逐阶段→实际 API／偏差／测试／性能／未完成 | 本次完成文档映射；开发者逐包补真实证据 |

## 8. 实施顺序、交接与性能

1. **P00/L01**：确认当前调用者、现行错误／对象合同和平台表，记录语义冲突；不能靠图索引 ready 省略源码确认。
2. **I01**：能力组合／冲突／派生／嵌套恢复／拒绝的规格先采纳，宿主授权保持不变。
3. **I02**：byte／UTF-8 的短读写语料，Native＋Memory 首个真实对照；抽象与后端一起反馈，不能只完成接口骨架。
4. **I03**：接现有异常清理，验证逆序与主体／关闭错误、重复关闭；在没有 Task 时先证明同步路径，取消验收等 A01 补齐。
5. **R01/A01**：roots/owner 与可传输值先定；再接 Task、取消、创建时 Context、父 Scope 退出与阻塞声明。
6. **G01**：REPL 和 GROIZ 的指定入口逐个迁移。clean cutover 迁移每个调用者后移除已废弃路径，不长期保留两套同义 API。

每个包的报告必须列实际文件／API、与本评审偏差及理由、具体命令／平台／profile、测试与 smoke 输出、性能测量、未完成与阻塞；没有真实实现就不能勾成已完成。多 agent 的所有权与合并门槛见路线图。

性能场景：Memory reader/writer、文件顺序和批量读写、小块／大块、多任务 IO、Context 查询、GF 动态分派。逐项记录入口、块大小、总字节、并发度、分配／复制次数、吞吐与延迟、重复次数、平台和构建 profile；对尚无 API 的项目标“等待 I02/A01”，不造 benchmark 名字或数值，不先引入通用 benchmark 框架。

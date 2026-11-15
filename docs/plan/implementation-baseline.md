# 实现基线与证据边界

基线整理日期：2026-11-04。本页是后续实现的起点，不是本轮测试报告。依据为本次阅读的源码、[迁移后的历史矩阵](feature-matrix.md)、[旧路线图](history/roadmap.md)及任务上下文；本文不把文档集成的构建／示例验收泛化为 runtime 全量测试、基准或发布，实际记录见[文档集成](documentation-reorganization.md#本轮集成记录)。上下文提供的起点 HEAD 为 `b461cb9`，未在这里重新核验为干净 checkout。

## 1. 默认执行链已经切换，收尾不是重做三引擎

- `langs/core/src/vm/loader.rs` 的 `run_source` 注册整份源码，以 Zio reader 读取，再逐个顶层 form 编译并立即在 VM 执行。前一个 form 的定义、宏、装载副作用对后一个可见；不是先把整文件编译完再执行。
- `compile_source` 保留整文件制品编译合同，不能为优化启动把两者混同。Rust AST 仍承担 stage-0 安装编译器；元循环求值器有教学与自描述价值，但不是并列生产语义权威。
- `langs/core/tests/vm_loader_contract.rs`、`toolchain_contract.rs`、`self_hosting.rs` 已有相关合同来源；“存在”不表示本轮跑过。旧矩阵中“三执行面一致”的描述属于其原始验收历史。
- 已有逐指令 fuel 与 VM 深度预算修复的历史记录；不能外推为编译、内存、阻塞 native 调用全部可抢占。
- **编译环境隔离已落地（WP-02，2026-11-05）**：环境分三层——共享 base（natives、syntax、stdlib、compiler/* 与 interpreter/* 机制原语）之下，用户根 `ctx.env` 与私有 `ctx.compiler_env` 为兄弟。前端束安装进 compiler_env，其闭包词法链 `compiler_env → base` 先于用户绑定解析机制名；用户宏经 `interpreter/env :lookup 0`（engine 根 env）进入编译器。`COMPILER_RESERVED` 保留名表与 `:refer` 拒绝已删除：用户 `:refer`/`def` 遮蔽 `get`/`map` 等名字全面放行，用户调用走用户绑定，后续编译不受影响（`vm_loader_contract` 四项隔离合同 + self-build --verify 固定点）。模块装载的子 context 继承装载方 compiler_env（`with_shared_modules_and_compiler`）；`register` 的幂等守卫改为查询 base，否则 meta 求值中的 require 会因新 State 的 fresh loader scope 退回 VM 分支。
- **逐 form 编译成本已测量（WP-04，2026-11-05，release/arm64）**：单个小 form 的相位分解为 zi-read ≈ 0.45ms、`zio--compile` ≈ 1.5ms、execute ≈ 7µs——成本在**编译器自身的 VM 执行**与 reader，前端解释/编译只差 ~0.2ms。据此**否证**了"预编译前端工件 + 惰性升级"方向：实测 40-form 单元解释路径 94ms、升级路径 145ms（install 68ms 无从收回），已撤销该实现。已落地的实测改进：artifact 的 span 解码改走 Rust reader（self-hosting 合同钉住两种 reader 的 span 相等），bundle install 从 1.64s 降到 31ms，且每 form execute 的 bind 不再经 Zio reader 二次读源。**下一批杠杆**（均需各自测量）：reader 的 `interpreter/chars` 逐字符记录模型、`zio--compile` 每 form 的固定开销、compile/execute spend 分账（仍未做）。

## 2. 数值：任意精度整数已落地，数值塔其余部分待提案

当前值表示的基础是 `i64` 整数与 `f64` 浮点。`builtins/numeric.rs` 中整数加、减、乘、取负与除法使用 checked 操作；整数除法仍按现有合同截断。历史记录还包括整数／浮点比较和 `eq?`／`eqv?`／`equal?` 分层修复，不在本轮重新声称通过。

WP-01（2026-11-05）已实施 ADR-028 的分阶段取舍：Rust reader 与 Zio interpreter reader 对**整数语法**超 i64 的字面量显式拒绝（`IntegerOutOfRange`，带 span），不再回退近似浮点；`inf`／`nan` 等无数字 token 不再被 f64 解析器吞成浮点字面量，保持符号。`json-parse` 保持既有边界：i64 精确保留、u64 范围显式拒绝、更宽的数按 JSON 交换惯例落 f64（已在代码注释与合同中声明）。链路验证在 `langs/core/tests/numeric_boundary_contract.rs`：读→编译→wire→VM→image 对 i64 端点、`2^53±1`、checked 溢出、除零、`i64::MIN / -1`、混合比较两种顺序保值或拒绝；wire 浮点常量的 Value 标记编码已修复为 `:value`（原 `:bits` 使 `deserialize_module`→`execute_module` 对任何含浮点常量的模块失败，属 WP-01 范围内发现并修复的预存在往返缺陷）。

大整数及精确数值能力属于语言目标；完整数值塔的类型集合、字面量和混合运算规则须以 ADR 中被采纳的合同为准，不因本次写计划自动采纳新语法或有理数 API。

**任意精度整数（2026-11-07，ADR-028 细则修订）**：WP-05 堆迁移落定后按期进入值表示——`Value::BigInt`（不可变精确整数，`num-bigint`，共享句柄不参与环回收）；超 i64 整数语法的字面量从过渡期「显式拒绝」改为精确值（双 reader 一致）；任一操作数为 bigint 时结果传染为 bigint，双机器整数保持 checked 语义不静默加宽；除法/取余向零截断；跨宽度比较与 `=`/`eqv?`/`equal?` 数值精确；bigint×浮点算术与排序类型化拒绝；JSON profile 与既有边界对称（i64 内精确、超界拒绝）；wire/镜像以十进制字符串编码，往返保真。全链验证在 `langs/core/tests/bigint_contract.rs`（9 项）。顺带发现并修复：三个合同经 `(require '[zio.interpreter :as zi])`（引号向量糖衣）到达 AST 面——该糖衣本就不工作（`do_require` 收到 quote 列表），测试靠「任何错误都算拒绝」通过；已改为经 `interpreter::eval_source` 直入。**require 引号向量糖衣是 WP-07 范畴的预存在缺陷，已记录未修。**

## 3. 堆：首个 collector 已落地（WP-05，2026-11-06）

ADR-031 的首个堆已实施：环成型类型（环境、绑定单元、ZOS 对象、泛型函数、类、条件、Future、Channel）全部迁入每线程实例注册表的 `Gc` 单元；立即值与 `im` 持久化集合保持原表示，Buffer 仍为 `Arc`（内容为纯字节）。收集器是非移动标记清扫的环回收器：强引用计数保持旧语义（克隆 O(1) 共享、末句柄丢弃即时释放、值可逃逸上下文），收集器把每单元强计数分账为同堆引用与堆外引用，回收不可达环。语言可观察行为不变——匿名 ZOS 实例深拷贝克隆、镜像/wire 往返、harness 值出口合同未改动。

实施中发现并修正的两处所有权事实：编译器 install 钩子原先捕获根 env（不透明 native 闭包成为永久外部根，上下文图永不可收——由 heap_lifecycle 合同发现，改为调用时经 `engine.env()` 解析）；`COMPILER_BINDINGS` 线程级注册表改为上下文内 `installed_bundle_names` + 按需授权（`EvalEngine::is_compiler_bundle_function`），线程不再滞留束函数。语言侧新增 `(gc-collect)` 显式收集入口（返回关键字统计表）；`send!` 满信道与 `recv!` 空信道由死锁改为结构化结果（mpsc 队列对收集器不可见，已换为可追踪 VecDeque——行为变化记录于矩阵）。

验收：`gc::` 单元测试 9 项、`heap_lifecycle_contract` 9 项、全量 434/0、self-build --verify 固定点（见矩阵 WP-05 节）。未声明：分代/增量/移动收集、每上下文堆选择、finalizer、长会话 RSS 仪表。精确大整数现在可以在已落定的表示上启动设计（基线第 2 节的推迟事由已解除）。

## 4. 控制：本地 call-cc、dynamic-wind 与会话暂停/恢复已落地（WP-06 切片 1/2/3，2026-11）

ADR-023 的完整多次调用一等续体已在权威 VM 实施：`(call-cc f)` 经编译器 lowering（`[:call-cc resume-pc]` + `[:call 1]`，回填 resume pc）在 run_loop 内快照整条帧链与动态链为堆值；`(k v)` 是控制转移错误（`EvalError::ContinuationTransfer`），沿错误路径只跑被弃 extent 的 cleanup，不触发 handler/legacy catch，由链持有 run_loop（run token 相等判定）恢复快照并推送交付值。快照按次克隆保证 multi-shot；env 为共享句柄；fuel 挂 engine 不回拨。跨 form 调用遵循逐 form 装载语义：被捕获 form 的剩余部分在调用方内完成，其值为调用方 form 的值——这是合同钉住的语义（continuation_contract 10 项）。book/language-reference 已承诺该语法；AST/元循环面类型化拒绝（ADR-021 权威唯一）。

实施中发现并修复：无上限运行不累计 fuel（`ceiling == 0` 早退，越界运行报告 0 步）——现始终累计。VM_DYN_FRAMES 链槽位在 Owner 退出后保留（同 engine 的逐 form loop 共享同链同 token，栈帧已排干无滞留）；跨 engine 进入仍走 Borrowed 隔离。

切片 2（2026-11-07）：`(dynamic-wind before thunk after)` 落地——`Instruction::DynamicWind/EndDynamicWind` + `DynFrame::Wind`（激活身份 id + before/after 一等函数值，堆可见）；错误与续体逃逸对被弃范围跑 `after`（内→外），续体重入对重建范围跑 `before`（外→外→内安装、逐帧装钩），公共前缀判定（调用点仍活跃且在捕获链中的范围）两个钩子都不重跑——同一形式两次激活是不同范围。合同 12 项（dynamic_wind_contract）钉住全部可观察语义，含 wire 往返与 GC 存活。

切片 3（2026-11-07）：会话内暂停/恢复按 ADR-032 落地——暂停是宿主驱动的冻结（外层循环执行检查点捕获整条帧链与动态链为快照，**不走清理**，与续体调用的弃置语义本质不同）；令牌 = `(run_id, version, expires_at)`（默认 5 分钟 TTL，单次使用，版本随恢复递增）；恢复在同线程同上下文延续（fuel 不重置、deadline/cancel 重新武装），先完成被捕获 form 再续源中剩余 form（逐 form 语义）。捕获只在最外层 run_loop 且执行阶段（run_source 在编译期关闸）；嵌套 native 调用中的请求顺延。合同 10 项（pause_resume_contract）+ MCP stdio 真实往返 2 项（pause/resume 工具、typed 拒绝）。

未声明（后续切片）：跨 native Rust 帧捕获的调用语义（跨越被弃 native 帧的 invoke 丢弃其部分产物——已记录规则）；续体/暂停快照序列化（镜像格式拒绝，跨进程重启后令牌为未知令牌）；跨进程活动栈迁移（明确非目标）。

## 5. 名称与导入：ADR-024 细则第一层已落地（WP-07 切片 1，2026-11-07）

语言 package 与符号身份（WP-07）按设计先行启动：先采纳 ADR-024 的名称解析与导入细则，再按细则实施。已落地：限定名语法（`pkg/path/name` 单个符号，包部分点分层，`/` 恰好一次）；解析次序（词法 → 全局 → 限定回退，仅已加载模块的显式 export）；限定访问是活的（每次求值重新经模块表解析，重注册立即可见），`:refer` 导入的是值快照；导入冲突类型化（命中本作用域 owned 绑定即报 `import conflict` 并报出两侧来源；同模块 re-require 幂等刷新；导入之后的 `def` 取代导入，且其后的 re-require 跳过本地定义——不对称规则及其理由记录在细则）；require 规格糖衣（`(require '[mod :as a :refer [x]])` 与不包裹向量等价，修复了矩阵记录的引号向量糖衣预存在缺陷）；定义中循环政策（`(module :m ... (require :m))` 报「仍在定义中」的类型化错误，不再误报「无 loader」）；导入台账随镜像编码与恢复保留（env 节点新增可选 `imports` 溯源，恢复时非法条目类型化拒绝）。继承名（内建）不在冲突检查内——导入遮蔽继承名是正常词法遮蔽，既有 `require_refer_may_shadow_frontend_globals` 合同保持绿。

切片 1 边界：一等 Package 对象、intern 符号身份、同拼写不同 package 的符号对象、宏阶段名称解析迁移是后续切片；`defpackage` 维持过渡桩（细则明确本切片不升级它）；`Session::eval` 每次构建独立上下文（与「每个代码块独立程序」一致）——跨 eval 的模块状态通过文件装载或镜像，不靠会话隐式保留。验收：`package_contract` 12 项（见矩阵）。

**切片 2（2026-11-07）：一等符号 Package 对象（ADR-024 细则 2）。** `Package` 从 53 行数据桩变为 Gc 堆身份对象（use 环成型、有界 Debug、`Value::Package` 成员；相等按堆单元）。「过渡桩」边界按期兑现：`defpackage` 升级为真声明（zio 关键字风格 `:use [...]`／`:export [...]`，旧 CL 列表桩不留）——按名创建或重声明，`:use` 目标必须已注册、`:export` 自动 intern；重声明**铸出新身份**携行 intern 集（与模块重注册同纪律），use/export 集替换。可见性核心 `package-lookup`：own 遮蔽继承、多源继承歧义类型化报错、use 链按 cell 去重。操作面九个 natives（find-package／package-name/exports/uses/lookup／intern／package-export／package-use／package?）。镜像：`package` 身份节点（同包单节点、use 环闭合、wire 白名单与 name 类型校验登记），恢复按名注册入目标上下文。包不持绑定值、不参与未限定符号读取——包↔reader/宏阶段集成是切片 3。验收：`package_contract` 21 项（+9，见矩阵）。

**切片 3（2026-11-08）：当前包动态上下文与宏阶段名称解析（细则 3）——WP-07 关账。** `(in-package :name)`/`(current-package)` 落地（上下文级动态状态，默认无）；单参 `(intern 'sym)` 以当前包为默认目标（显式包参数优先；无当前包类型化错误）；当前包**不参与读取与值解析**——细则 1 的拼写身份边界保留，读取期符号携带包身份明确为需新细则的全链变更。宏阶段名称解析按实验钉进合同：模块内定义宏的宏体自由名解析在定义处 env（未导出的模块内部名可见），消费者同名绑定不泄漏进宏体——此前无合同，本片补上。委托宏补齐 defining/package/current-package 三组方法（trait 默认端口陷阱第三例）。消费者迁移核清：无消费者依赖被移除的旧桩。WP-07 至此按「语言名称系统」口径完整交付：package 身份与可见性、module 装载与导出、限定名、导入冲突/幂等/遮蔽、别名、糖衣、循环、镜像身份、当前包上下文、宏阶段解析各有合同钉住；未做且需新细则的是符号对象携带包身份（reader/wire/镜像全链）。验收：`package_contract` 26 项（+5，见矩阵）。

## 6. 堆、控制与 ZOS package

| 议题 | 已有起点 | 实际缺口 |
| --- | --- | --- |
| 堆与 GC | **已实施（WP-05，见第 3 节）**：Gc 单元注册表 + 非移动标记清扫环回收；roots 涵盖栈、环境、模块、宏、native callback（显式外部根）、镜像 | 每上下文堆选择、移动收集器、分代策略未做（ADR-031 明确非目标）；continuation 暂停状态的 roots 接 WP-06 |
| 线程与 async | `Value` 为 `!Send`；`builtins/concurrency.rs` 明确 `future-call` 在调用线程同步求值，channel 是缓冲／宿主驱动机制 | 真正调度、异步等待、取消传播、跨 VM 传值和线程隔离没有完整合同与实现；GC 不自动赋予 Send/Sync，不以同步 future 名称冒充并发 |
| 本地 condition/restart | 已有同步 handler/restart/cleanup 与 VM 恢复合同；**本地 `call-cc`（切片 1）、`dynamic-wind`（切片 2）与会话暂停/恢复（切片 3，ADR-032 令牌协议）已实施，见第 4 节**，语义由 continuation_contract、dynamic_wind_contract、pause_resume_contract 与 MCP stdio 往返钉住 | 跨 owner 调用的完整合同、跨进程活动栈迁移待后续（后者为明确非目标）；静态 image 不是活动调用栈 |
| ZOS／MOP | `zos/{class,gf,object,apply}.rs` 及 Zio 库已有对象与泛型分派子集 | 完整 MOP、类／方法重定义与缓存失效需要明确合同和行为验收，不以目录存在宣称完备 |
| ZOS package | `zos/package.rs` 有 `Package` 数据结构和基本查找；现有 `module/export/require` 有独立实现；**WP-07 切片 1（2026-11-07）：ADR-024 名称解析与导入细则已采纳并落地**——限定名语法、导入冲突类型化、幂等刷新、定义遮蔽、规格糖衣、定义中循环、镜像台账；**切片 2：一等符号 Package 对象落地**——`Value::Package` 堆身份、`defpackage` 真声明（重声明铸新身份）、`package-lookup` 可见性（own 遮蔽继承、歧义类型化）、九个操作 natives、镜像身份节点；**切片 3（2026-11-08）：当前包上下文（in-package/current-package/intern 单参）+ 宏阶段名称解析合同——WP-07 关账**（见第 5 节） | 符号对象携带包身份（reader/wire/镜像全链）需新细则；ZOS package 不等于依赖包管理 |

ADR-022／023／024 是设计与实施分开的三项，均不能因为 ADR 文件存在而记作交付。heap roots 是完整 continuation 与长期 FFI callback 的真实前置，但不是文档、数值正确性、基准修复或包解析设计的前置。

## 7. I/O、预算与受限执行

`src/io.rs` 的 `IoHost` 提供输出、行输入、整文件字符串读写、路径与存在性接口；已有 `StdIoHost`、捕获输出和内存缓冲宿主。它不等于统一端口／流：资源 owner、close、二进制／文本、部分读写、EOF、背压、异步与取消仍需合同和端到端实现。历史[可组合 I/O 评审](history/specs/2026-11-02-composable-io-review.md)是输入，不是已交付 API。

harness／MCP 已有会话、输出捕获、fuel、deadline、深度与检查点取消的源码和历史验收。剩余边界必须分账：编译／宏预算、内存／句柄预算、非协作 native 调用、进程组隔离、关闭后资源回收、远程恢复。浏览器 Worker 销毁能止住该 Worker，不证明任意 native 调用可取消；JS interop 可触及网络等 Worker API，文档执行器不是安全沙箱。

## 8. FFI、包与平台消费

- **FFI**：native QuickJS 及 browser JS bridge 已有实现，身份、BigInt、错误和部分限额有历史合同。通用引擎协议、稳定 Rust／Zig 双向高层边界、sidecar 生命周期、通用 callback owner／释放、跨 profile 一致性未齐备。Rust/JS 直接嵌入已有装配入口，但统一公共 API 未完成。出站 FFI、入站嵌入、宿主可 import 模块、真正源码转译分开验收；旧 Python/Go 扩展需求保留在历史任务，不替代七项目标中的 Zig。
- **现代包管理**：授权根内 `require`／模块导出已有，不等于已有清单、版本解析、锁文件、内容校验、离线缓存、依赖图与供应链政策。库目录存在也不等于可独立安装和升级。包身份／版本可以先设计和实现解析，不等整个 GC 或 call/cc 完成；需新运行时 package 语义的装载部分再按真实依赖接入。
- **制品**：`.zioc`、静态 `.zio-image`、native/browser/WASI 应用已有实现和不同范围的历史验收。native runtime+payload 不等于机器码 AOT；首阶段固定点自举不等于没有 Rust 机制层。
- **发行与平台**：历史矩阵记录 Linux 双架构发行与 macOS aarch64 源码／安装实测；本轮没有复验 registry、归档、macOS 发布或 CI。Windows、其他 ABI/架构及嵌入式各需独立证据；Linux 专属隔离不能用空实现迁到其他平台。ARM Linux 网关不是 MCU，ESP32 也不是 ARM。
- **公共包收敛**：少量公共 Rust/npm 包、统一版本及公共 WASM 名称是既有方向，不能凭文档宣布 registry 改名已完成。完整干净安装、资源闭包、browser DOM、固定 wasmtime 版本与长期会话仍分别验收。

## 9. 下一步选择

阶段 B（WP-01～04）与阶段 C 的 WP-05 堆、WP-06 全部本地切片（call-cc、dynamic-wind、会话暂停/恢复）、精确大整数（ADR-028 细则）与 WP-07 全部切片（名称与导入、一等 Package、当前包上下文与宏阶段——见第 5 节）已交付（各节见上）。WP-07 至此完整交付。后续按[路线图](roadmap.md)的真实前置推进：FFI（WP-09）、平台（WP-11）、依赖包管理（WP-08，装载对接 WP-07 的名称规则）可并行。每次新证据追加到[矩阵](feature-matrix.md)，不更改历史数字以伪装重跑。

**包分层分离（2026-11-09，ADR-042）**：`libs/` 收敛为领域中立内置包 std/numa/rill（加 interop 边界包装）；loom 整体（libs/loom 七包 + apps/loom 应用 + contribs/native/loom 传输适配器）分离为独立仓库 use-zio/loom（groiz 同模式：子模块 + path 依赖 zio）；learn 按产品决定移除。CLI `--app-share` 改可重复（config `:app-shares` 向量 + `:app-share` 首根兼容），应用经多根授予解析跨仓包。验收：全 workspace --all-features 626/0（干净 worktree）、self-build --verify 字节相等、loom 仓库合同绿、groiz 适配后 185/0。判定依据与依赖方向实证见[审核报告](history/2026-11-09-package-layering-review.md)。

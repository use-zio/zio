# 实现基线与证据边界

基线整理日期：2026-11-04。本页是后续实现的起点，不是本轮测试报告。依据为本次阅读的源码、[迁移后的历史矩阵](feature-matrix.md)、[旧路线图](history/roadmap.md)及任务上下文；本文不把文档集成的构建／示例验收泛化为 runtime 全量测试、基准或发布，实际记录见[文档集成](documentation-reorganization.md#本轮集成记录)。上下文提供的起点 HEAD 为 `b461cb9`，未在这里重新核验为干净 checkout。

## 1. 默认执行链已经切换，收尾不是重做三引擎

- `langs/core/src/vm/loader.rs` 的 `run_source` 注册整份源码，以 Zio reader 读取，再逐个顶层 form 编译并立即在 VM 执行。前一个 form 的定义、宏、装载副作用对后一个可见；不是先把整文件编译完再执行。
- `compile_source` 保留整文件制品编译合同，不能为优化启动把两者混同。Rust AST 仍承担 stage-0 安装编译器；元循环求值器有教学与自描述价值，但不是并列生产语义权威。
- `langs/core/tests/vm_loader_contract.rs`、`toolchain_contract.rs`、`self_hosting.rs` 已有相关合同来源；“存在”不表示本轮跑过。旧矩阵中“三执行面一致”的描述属于其原始验收历史。
- 已有逐指令 fuel 与 VM 深度预算修复的历史记录；不能外推为编译、内存、阻塞 native 调用全部可抢占。
- **编译环境隔离已落地（WP-02，2026-11-05）**：环境分三层——共享 base（natives、syntax、stdlib、compiler/* 与 interpreter/* 机制原语）之下，用户根 `ctx.env` 与私有 `ctx.compiler_env` 为兄弟。前端束安装进 compiler_env，其闭包词法链 `compiler_env → base` 先于用户绑定解析机制名；用户宏经 `interpreter/env :lookup 0`（engine 根 env）进入编译器。`COMPILER_RESERVED` 保留名表与 `:refer` 拒绝已删除：用户 `:refer`/`def` 遮蔽 `get`/`map` 等名字全面放行，用户调用走用户绑定，后续编译不受影响（`vm_loader_contract` 四项隔离合同 + self-build --verify 固定点）。模块装载的子 context 继承装载方 compiler_env（`with_shared_modules_and_compiler`）；`register` 的幂等守卫改为查询 base，否则 meta 求值中的 require 会因新 State 的 fresh loader scope 退回 VM 分支。
- **逐 form 编译成本已测量（WP-04，2026-11-05，release/arm64）**：单个小 form 的相位分解为 zi-read ≈ 0.45ms、`zio--compile` ≈ 1.5ms、execute ≈ 7µs——成本在**编译器自身的 VM 执行**与 reader，前端解释/编译只差 ~0.2ms。据此**否证**了"预编译前端工件 + 惰性升级"方向：实测 40-form 单元解释路径 94ms、升级路径 145ms（install 68ms 无从收回），已撤销该实现。已落地的实测改进：artifact 的 span 解码改走 Rust reader（self-hosting 合同钉住两种 reader 的 span 相等），bundle install 从 1.64s 降到 31ms，且每 form execute 的 bind 不再经 Zio reader 二次读源。**下一批杠杆**（均需各自测量）：reader 的 `interpreter/chars` 逐字符记录模型、`zio--compile` 每 form 的固定开销、compile/execute spend 分账（仍未做）。

## 2. 数值：字面量拒绝已落地，精确数值塔仍是目标

当前值表示的基础是 `i64` 整数与 `f64` 浮点。`builtins/numeric.rs` 中整数加、减、乘、取负与除法使用 checked 操作；整数除法仍按现有合同截断。历史记录还包括整数／浮点比较和 `eq?`／`eqv?`／`equal?` 分层修复，不在本轮重新声称通过。

WP-01（2026-11-05）已实施 ADR-028 的分阶段取舍：Rust reader 与 Zio interpreter reader 对**整数语法**超 i64 的字面量显式拒绝（`IntegerOutOfRange`，带 span），不再回退近似浮点；`inf`／`nan` 等无数字 token 不再被 f64 解析器吞成浮点字面量，保持符号。`json-parse` 保持既有边界：i64 精确保留、u64 范围显式拒绝、更宽的数按 JSON 交换惯例落 f64（已在代码注释与合同中声明）。链路验证在 `langs/core/tests/numeric_boundary_contract.rs`：读→编译→wire→VM→image 对 i64 端点、`2^53±1`、checked 溢出、除零、`i64::MIN / -1`、混合比较两种顺序保值或拒绝；wire 浮点常量的 Value 标记编码已修复为 `:value`（原 `:bits` 使 `deserialize_module`→`execute_module` 对任何含浮点常量的模块失败，属 WP-01 范围内发现并修复的预存在往返缺陷）。

大整数及精确数值能力属于语言目标；完整数值塔的类型集合、字面量和混合运算规则须以 ADR 中被采纳的合同为准，不因本次写计划自动采纳新语法或有理数 API。精确大整数的实现推迟到 ADR-022 句柄堆迁移之后，避免在将被替换的值表示上迁移两遍。

## 3. 堆、控制与 ZOS package

| 议题 | 已有起点 | 实际缺口 |
| --- | --- | --- |
| 堆与 GC | 现有值／环境使用引用计数与内部可变性；闭包能形成引用环；静态镜像已有对象图机制 | ADR-022 的 VM 拥有堆、句柄、roots 与回收尚未实施；需要覆盖栈、闭包、模块、宏、native callback、镜像和暂停状态；不要求在活动堆热切换 GC |
| 线程与 async | `Value` 为 `!Send`；`builtins/concurrency.rs` 明确 `future-call` 在调用线程同步求值，channel 是缓冲／宿主驱动机制 | 真正调度、异步等待、取消传播、跨 VM 传值和线程隔离没有完整合同与实现；GC 不自动赋予 Send/Sync，不以同步 future 名称冒充并发 |
| 本地 condition/restart | 已有同步 handler/restart/cleanup 与 VM 恢复合同、历史编译制品验收 | 完整 `call/cc`（ADR-023）、活动状态暂停／远程 resume、取消／预算条件与资源重新进入规则尚待实现；静态 image 不是活动调用栈 |
| ZOS／MOP | `zos/{class,gf,object,apply}.rs` 及 Zio 库已有对象与泛型分派子集 | 完整 MOP、类／方法重定义与缓存失效需要明确合同和行为验收，不以目录存在宣称完备 |
| ZOS package | `zos/package.rs` 有 `Package` 数据结构和基本查找；现有 `module/export/require` 有独立实现 | ADR-024 的语言 package 语义尚未完成；符号身份、导入／导出冲突、reader/编译期绑定与迁移需要贯通；ZOS package 不等于依赖包管理 |

ADR-022／023／024 是设计与实施分开的三项，均不能因为 ADR 文件存在而记作交付。heap roots 是完整 continuation 与长期 FFI callback 的真实前置，但不是文档、数值正确性、基准修复或包解析设计的前置。

## 4. I/O、预算与受限执行

`src/io.rs` 的 `IoHost` 提供输出、行输入、整文件字符串读写、路径与存在性接口；已有 `StdIoHost`、捕获输出和内存缓冲宿主。它不等于统一端口／流：资源 owner、close、二进制／文本、部分读写、EOF、背压、异步与取消仍需合同和端到端实现。历史[可组合 I/O 评审](history/specs/2026-11-02-composable-io-review.md)是输入，不是已交付 API。

harness／MCP 已有会话、输出捕获、fuel、deadline、深度与检查点取消的源码和历史验收。剩余边界必须分账：编译／宏预算、内存／句柄预算、非协作 native 调用、进程组隔离、关闭后资源回收、远程恢复。浏览器 Worker 销毁能止住该 Worker，不证明任意 native 调用可取消；JS interop 可触及网络等 Worker API，文档执行器不是安全沙箱。

## 5. FFI、包与平台消费

- **FFI**：native QuickJS 及 browser JS bridge 已有实现，身份、BigInt、错误和部分限额有历史合同。通用引擎协议、稳定 Rust／Zig 双向高层边界、sidecar 生命周期、通用 callback owner／释放、跨 profile 一致性未齐备。Rust/JS 直接嵌入已有装配入口，但统一公共 API 未完成。出站 FFI、入站嵌入、宿主可 import 模块、真正源码转译分开验收；旧 Python/Go 扩展需求保留在历史任务，不替代七项目标中的 Zig。
- **现代包管理**：授权根内 `require`／模块导出已有，不等于已有清单、版本解析、锁文件、内容校验、离线缓存、依赖图与供应链政策。库目录存在也不等于可独立安装和升级。包身份／版本可以先设计和实现解析，不等整个 GC 或 call/cc 完成；需新运行时 package 语义的装载部分再按真实依赖接入。
- **制品**：`.zioc`、静态 `.zio-image`、native/browser/WASI 应用已有实现和不同范围的历史验收。native runtime+payload 不等于机器码 AOT；首阶段固定点自举不等于没有 Rust 机制层。
- **发行与平台**：历史矩阵记录 Linux 双架构发行与 macOS aarch64 源码／安装实测；本轮没有复验 registry、归档、macOS 发布或 CI。Windows、其他 ABI/架构及嵌入式各需独立证据；Linux 专属隔离不能用空实现迁到其他平台。ARM Linux 网关不是 MCU，ESP32 也不是 ARM。
- **公共包收敛**：少量公共 Rust/npm 包、统一版本及公共 WASM 名称是既有方向，不能凭文档宣布 registry 改名已完成。完整干净安装、资源闭包、browser DOM、固定 wasmtime 版本与长期会话仍分别验收。

## 6. 下一步选择

优先完成 WP-00 对本次目标／决策与文档职责的集成验收。随后 WP-01 数值正确性、WP-02 编译环境隔离、WP-03 测量工具修复可以并行；它们均不等 GC。堆与 roots 的 WP-05 接上长期生命周期与控制，package、FFI、平台按[路线图](roadmap.md)的真实前置推进。每次新证据追加到[矩阵](feature-matrix.md)，不更改这里引用的历史数字以伪装重跑。

# 第三批验收记录：控制与效应／堆与 GC／任务与宿主／I/O 模型（语言战役第三片）

- 日期：2026-11-21
- 章节：逐章计划第三批四行（控制与效应、堆与 GC、任务与宿主、I/O 模型）；批次约定「先以确定性用例分别验证控制转移、根集和任务取消，再跑真实 HTTP 场景。用输出、事件和资源统计说明哪个机制负责哪一步」
- 源码修订：main @ 6748b18（父仓）/ c3499bc（zio 仓）之上的分支头
- 工作区限定：zio 主仓独立分支工作树；apps/server/selfcheck.mjs 与 tools/build-site-zioge.sh 的 P7-c 未提交改动全程未混入
- OS／CPU：macOS 26.6.2／Apple Silicon（arm64）
- 构建模式：debug（CLI 实跑＋合同测试）；性能断言未做（release 单独口径）
- 运行 profile：脚本面（`zio -` stdin）、VM 权威面（Session.eval / bytecode 面）、真实 TCP（host crate transport）
- 依赖规则：ADR-021（VM 权威面）、ADR-023（续体与动态范围）、ADR-031（堆策略）、ADR-032（冻结暂停）、ADR-043（效应处理与调度器）、ADR-046（统一 I/O 合同）、ADR-050（多值交付）

## 〇、两处 VM 真缺陷（实测逼出，最小复现→修复→回归）

第三批的确定性用例在开局探针阶段就逼出两处实现缺陷——都不是语义分歧，是 ADR 已承诺、实现未兑现：

### 1. park 冻结的动态链纪律（ADR-043 S2 × 多 fiber）

**复现**：fiber A 在 wind extent 内 park（sleep 60000）；fiber B 完成（`Return`/`TailCall`）即被拒——`return with an unclosed dynamic scope`／`tail call would discard a dynamic scope`。**一个挂起中持有 extent 的 fiber 让同 run 的其他 fiber 无法完成**；单 fiber 场景（既有 `dynamic_wind_extent_survives_the_park_and_resumes_inside`）测不到。

**机理**（三处纠缠）：① park 捕获**整条**共享动态链（skip(holder)=0，注释自认「the fiber itself is the delimiter」）——把别的 fiber 的活动 extent 也偷进自己的快照；② park 返回**不摘链**——冻结 extent 滞留共享链；③ resume **整链替换**——误把异己 extent 当自己的开放动态范围（owner_depth 跨激活深度误配）。ADR-043 实施增补注里「resumed 快照 dyn_base=0（整链归快照所有）」的修复只对**单 fiber** 成立——多 fiber 时「整链」不属于任何单一 fiber。

**修复**（engine.rs）：park 只捕获本激活 `dyn_base` 之上的帧＋冻结即摘链（与 ADR-032 pause 的「捕获即清链」同纪律——pause 是整运行冻结故摘全链，fiber park 只摘自己的）；resume 改**压回**而非替换（pause resume 压回空链，行为不变；fiber resume 压回自己的帧，嵌套进驱动者的 extent 之下）。call-cc 的同环转移路径（token 校验的 `resume_continuation`）不受影响——它与 fiber 唤醒/pause 恢复共用 `Continuation` 形状但走不同入口。

**回归**：scheduler/pause_resume/continuation/dynamic_wind/effect/vm_condition/condition_restart/meta_condition 等 13 套件 183 测试全绿（修复当天两轮：park 修复后 8 套件、winds_popped 修复后 13 套件）。

### 2. transfer 重入的公共前缀记录跨激活层丢失（WP-06 slice 2）

**复现**：wind 在**函数层内**（如 probe-with 的 body thunk）+ handle + handler 内 resume——wind 的 before 重跑两次、exit 恰一次（enter/exit 不平衡）。顶层 wind 的同形状（单激活）干净——既有 effect_contract item 9（「wind thunks observe the suspension exactly once」）恰好只钉了单激活形状。

**机理**：unwind 的 `winds_popped`（transfer acceptance 的 skip 名单来源）声明在**最外层错误循环内**——每跨一层激活（弹出 caller 帧进入下一轮）重置一次。公共前缀 extent 在较早轮弹出（common 检查通过、记录进当轮名单），acceptance 读到的只剩最后一轮的记录 → resume 重装时这些 extent 不在 skip 名单 → before 重跑。

**修复**（engine.rs）：`winds_popped` 提升到错误事件级（每个错误 episode 一份，跨激活层累积）。acceptance 后的 `clear()` 保留（multi-shot 卫生）。

**回归**：同上 13 套件全绿；`control_transfer_contract` 的函数层与嵌套 wind 用例钉住两形状（enter/exit 恰各一次、退出次序内层先）。

### 3. wasm profile 的调度器从不可用变可用（时间恐慌 + sleep 门控）

wasm 探针（重建包）跑 fiber 用例触发 `RuntimeError: unreachable`——**旧提交的 wasm 包同样触发**（非本批回归，wasm 上调度器从未可用）。装诊断钩子取到真实消息：`time not implemented on this platform`——wasm32 的 std 无 Instant。两处根源：① `run_quiescent` 驱动环**无条件**取时钟（哪怕没有任何定时器）；② sleep 的 park 捕获构造 deadline 必经 Instant——wasm 上任何 fiber 都 trap。

**修复**（scheduler.rs）：① 驱动环只在 timers 非空时碰时钟；② sleep 是墙钟操作，wasm32 上**不注册**——`(perform (sleep 1))` 得到类型化 `unhandled effect: sleep`（带 span），不留挂起死角（deadline=None 会永久卡住驱动器）。**wasm 边界终态**：yield 型 fiber（轮转/排队收割/取消协作/park 共存）全可用（探针 9/9 全过）；sleep 型 fiber 需要能交付定时器的宿主能力（JS 宿主注册自己的 op）——与「阻塞外部调用的取消与唤醒能力由宿主 profile 说明」（runtime-features I/O 章）口径一致。原生面行为不变（cfg 门控）。诊断后 panic 钩子已撤（不入库）。

## 一、控制与效应章——同一计算的五路径矩阵

`control_transfer_contract`（9 测试，VM 权威面）。**同一骨架**（dynamic-wind 带 :enter/:exit 日志的 probe-with）逐个切换五种控制路径，记录结果与清理次序：

| 路径 | 日志（实测） | 结果 | 清理 |
| --- | --- | --- | --- |
| 正常返回 | enter → body → work → exit | 体值 | exit 恰一次 |
| restart 恢复 | enter → body → signaling → restarted → exit | restart 值 42 | **signal 穿出 extent、restart 回到体内、exit 恰一次**（restart 转移不是 unwind） |
| 完整续体重入（multi-shot） | 首遍 enter→body→body-end→exit；重入 enter→body-end→exit | 重入重绑捕获点绑定 | **已退出的 extent 重跑 before/after**；call-cc 之前的体不重跑；体对可变单元的改写跨重入可见（计数 2） |
| 效应恢复 | enter → body → performing → handling → exit | resume 值 | **extent 观测挂起恰一次**（WP-06 公共前缀——函数层与嵌套 wind 双形状回归钉） |
| 取消（scope 收割挂起 fiber） | enter → canceler-wakes → run-complete | — | **收割的挂起 fiber 不跑 after**（见任务章议题） |

多值交互（ADR-050）：resume 路径按**单值**交付——子句产出多值、perform 点只收主值（`multiple-value-bind` 实测第二值为 nil）。

事件口（「哪个机制负责哪一步」）：每个机制的转移动作经具名编译函数，事件轨迹按变体次序点名机制（transfer-by-restart / re-enter-by-continuation / resume-effect / cancel-scope 各现一次且次序正确）；资源统计：`(gc-collect)` 的 :collections ≥ 1 可见。实测发现具名调用在**尾位置**报告为 tail-call 事件（detail 同为被调名）。

顶层 form 是 run 边界：跨 form 调用续体是类型化拒绝（「continuation escaped its run」——continuation_contract 已钉），统一矩阵因此以单个 `do` 形承载续体变体。

## 二、堆与 GC 章——三类根逐个释放

`heap_lifecycle_contract` 扩展 2 测试（原有 7 个覆盖语言引用根、共享别名、镜像根、失败残留、稳态）。章节实验要求「依次用普通外部引用、挂起计算或宿主回调保留环，分别释放这些根」——既有合同已钉语言引用与镜像根，本批补**挂起计算根**的两条确定性证据：

1. **挂起任务根，收割释放**（语言内对拍）：同 spawn/park/收割形状跑两遍——对照组 fiber 无环、实验组 fiber 自建 env→fn→env 环。两次强制收集的 :total-collected 差值即环的格子（control < treatment，严格递增）。环在挂起期间被调度器快照持有（根活着），收割丢快照即释放——**收割即释放根**由差值一锤定音：若挂起期间环未被根住，实验组差值与对照组相同。
2. **paused 运行的子图**（Rust 侧对拍）：暂停 landed 后强制收集，恢复后体的 bump 回调仍能调用环内闭包（计数 = 前后两访 2）——**子图在暂停期间是真根**；会话丢弃后收集，:total-collected 增长——最后一处根释放才回收。

闭包仍可调用、共享身份保持由原 `shared_value_is_kept_while_any_root_holds_it` 与续体根（continuation_contract 的 rooted_continuation_survives）承载，本记录引用不重复。

## 三、任务与宿主章——三个取消时点与两条边界

`task_cancellation_contract`（7 测试，VM 权威面）。调度器协作式单线程（ADR-043 决定 7 / ADR-014），「X 期间取消」有精确的力学含义：

| 取消时点 | 实测 |
| --- | --- |
| **计算期间** | 跑动中的 fiber 不可打断：取消只在 fiber 自己的检查点被观察——显式 `scope-cancelled?` 探查（实测首轮即见，提前退出且 after 跑）或 yield/park；**无检查的计算跑满全程**（10 万次循环完整结束、extent 正常关闭）——不可抢占是边界本身，两面都钉 |
| **挂起期间** | yield 后排队（ready）的 fiber 被收割：chunk 2 与 extent 清理都不再运行；挂起（parked）于 60s 的 fiber 收割后**计时器被剪**——run! 不等满 60s（收割语义的直接观测） |
| **宿主调用期间** | 原生调用**不被取消中断**：取消先落地，调用的结果照常算出并被记录，下一个检查点才见取消——协作退出带清理 |

**任务树传播**：root→child→leaf 子树 + 表亲 scope。root 取消收割 child/leaf（挂起中、计时器剪除——run! 快速返回的直接证据），表亲的短睡 fiber 正常醒来完成——**传播严格沿子树向下**。

**权限边界**：无 FileRead 的 fiber `slurp` → `EvalError::CapabilityDenied` 类型化穿越 run! 边界（调度器不吞）；授予 FileRead 后闸门放行、失败形状变为 substrate 自身的 miss——**类型化拒绝只有闸门一个生产者**，任务内外一致。

**收尾议题（如实钉住，立案待裁决）**：收割的挂起/排队 fiber，其 wind extent 的 after **不运行**（快照直接丢弃，scope_cancel 注释自认「parked snapshots are dropped」）。而「取消点在 extent 内 after 必跑」的既有保证只覆盖**同步取消**（fiber 活跃时取消沿 unwind 走）。ADR-043 承诺 extent 跨 park 存活，但没说收割时清理归谁——I/O 章规范「任务取消或终止按资源作用域收尾」在此出现空档。取舍方向：(a) 收割时驱动各快照做 unwind（成本：收割路径逐 fiber 重入引擎）；(b) 文档化「收割即丢弃，清理归任务自身协作（检查点退出才跑清理）」并写进任务章与 I/O 资源作用域条款。合同现状按 (b) 的行为如实钉住（control_transfer 取消路径 + 本章挂起路径），裁决落地后改断言即可。

## 四、I/O 模型章——真实 HTTP 场景

`http_io_contract`（9 测试，host crate，全部真实 TCP：transport listener + ureq 客户端；`.zio` 泵 profile 的 host natives 是同一 Server 的薄包装，语言侧行为随站点部署的 apps/server 泵验证）。

**整缓冲基线（字节一致）**：1 MiB 二进制模式（含 NUL/CRLF 相似序列/高位字节）POST → 泵回显 → 服务端与客户端双向逐字节相等；分块（chunked）上传 40 KB → 回显逐字节相等。

**流式缺口（按计划要求记录可复现缺口与所需宿主能力）**：传输把**整个 body 物化后才分发**——确定性演示：body 分三块滴灌（间隔 200ms），`next()` 在最后一块落地前不返回（时间戳断言：分发时刻 ≥ 末块时刻，且滞后 < 600ms）。流式上传（边读边算摘要、部分输入原子提交）需要的宿主能力尚不存在：**增量 body 迭代操作**（按块取 body 的 native 面）。缓冲峰值受 max-body-bytes 上限约束（8 MiB 默认/64 MiB 顶）。

**边界**：max-queue 1 时第二连接 503（第一交换占住队列槽的确定性构造）；Content-Length 超过 max-body → 400；头洪泛（70 KB 单头）→ 400。慢客户端（头滴灌 600ms，deadline 3s 内）正常服务且逐字节正确；停滞客户端（半截头后卡住）撞交换 deadline 被拆线（HTTP 拒绝或裸关闭两种形状皆合法），**服务器照常服务下一个请求**。

**断连清理**：完整请求后挂断——泵侧要么已剪除（next 返回 None）要么 reply 落进死交换（投递失败发生在交换任务内，reply 返回值不可见——如实钉住）；下一客户端照常服务。断连时句柄关闭与临时数据清理由传输层 Drop（Server::close）与交换任务终止承载。

**并发 SSR**：8 客户端同时拨入，泵串行服务（ADR-012 单线程），各自字节精确返回。

**摘要门（校验→原子提交）**：声明校验和 vs 实收字节——匹配 → 200 + 提交文件存在且字节完好（staging 经 rename 原子落位）；不匹配 → 422、提交文件不存在、staging 已清理——**错误摘要不产生提交**的提交点语义成立。

**内存宿主对照**：字节一致与失败路径的核心由 core 的 BufferIoHost/CapturingIoHost 既有测试承载（runtime/harness 合同），本记录不重复；真实 HTTP 的独有观测（流量、断连、缓冲峰值）由本章合同承载。

## 合同与文档清单

- `control_transfer_contract`（9 测试）：控制与效应章五路径统一矩阵 + 两缺陷回归钉 + 多值交互 + 事件点名
- `heap_lifecycle_contract`（9 测试，+2）：挂起任务根收割释放、paused 子图存活
- `task_cancellation_contract`（7 测试）：三取消时点 + 任务树传播 + 权限边界两面
- `http_io_contract`（9 测试，host crate）：整缓冲基线、流式缺口演示、边界、慢客户端、停滞、断连、并发 SSR、摘要门
- 修复文件：langs/core/src/vm/engine.rs（park 捕获/摘链 + resume 压回 + winds_popped 提升）
- language-design-review 第 8/9/10/11 章补实测取证段

## wasm 探针清单（重建包，node fed-Buffer 法，9/9 全过）

多 fiber 共存（yield 型）、函数层 handle×wind 恢复恰一次、续体重入已退出 extent、排队收割（现状钉）、取消协作检查点、wasm 上 sleep 类型化拒绝、letfn 互递归、into 列表收向量、跨宽键命中。

## 立案 issue（本轮验收产物）

- 挂起任务收割的 extent 清理归属（取舍 a/b，见任务章「收尾议题」）
- 流式上传缺口：传输整缓冲物化，需宿主增量 body 迭代能力（I/O 章实验的辨别实验目标 language-standard.org:127）

## 测量边界

- 全部语义断言在 debug 权威面；AST/meta 面对可取消/效应/续体的差异由既有合同承载（AST/meta 拒绝 perform/call-cc——ADR-021 stage-0），本记录不重复
- 慢客户端/停滞/断连用例的时序余量按 debug 构建校准（100-800ms sleeps），CI 慢机的余量沿 pause_resume_contract 的重-arm 纪律处理
- 收割后不跑清理的行为按现状钉住；裁决（issue）落地后需同步改 control_transfer 与 task_cancellation 的两处断言
## 全新全仓门（防陈旧二进制口径）

`cargo test --workspace --exclude zio-lang --no-fail-fast`，本分支提交树全新重编译（engine.rs/scheduler.rs 变更触发全量）：**92 套件 / 1172 passed / 0 failed**；self_hosting 4/4（debug 单线程约 55 分钟，与 main 基线同量级非回归）。host crate 全套件（transport/isolation/mount/provider/experiment 等）在内。

## 测量边界

- 真实 HTTPS（TLS）不在传输面内（ureq 客户端支持 http/https，监听面仅明文）——镜像/工作区/外部绑定三类资源的语言侧分类由 apps/server 的资源路径承载
- 并发 SSR 的「并发」指连接并发（泵串行处理，ADR-012）；单请求内的并行处理不在 VM 语义面

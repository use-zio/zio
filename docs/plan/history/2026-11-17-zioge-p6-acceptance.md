# zioge 战役 P6 验收记录

- 日期：2026-11-17。
- revision：`feat/zioge-live-exploration` @ `8351f5e`（P6-a 合并）→ `d1be16e`（P6-b 合并）。
- 工作区限定：主 checkout `/Volumes/Data/Projects/zios/zio`；P6-a 由 agent 在 `/Volumes/Data/Projects/zio-p6a-wt/p6-concepts`（`feat/zioge-p6a-concepts`，3 commit）、P6-b 由 agent 在 `/Volumes/Data/Projects/zio-p6b-wt/p6-experiments`（`feat/zioge-p6b-experiments`，5 commit）交付，主会话逐个复核 diff 范围 + 独立复验关键门后合并。两 agent 曾因配额耗尽中断，SendMessage 复活后继续完成。环境：macOS arm64（M4）、rustc/cargo 1.99.1。
- 全量门口径沿用：`RUST_MIN_STACK=134217728 cargo test --workspace --all-features --exclude zio-lang`（zio-lang 排除＝预存在 pyo3/libpython 环境缺口）。

## P6-a：内容图谱（agent 交付，8351f5e 合并）

交付（3 commit，28 文件 +2384/−1，全在 `apps/site/{content,scripts,package.json,public/data}`）：

1. **概念数据模型**：头关键字 `#+ID`（kebab-case）/`#+VERSION`/`#+LANG`/`#+TITLE`/`#+REVISION`/`#+RELATIONS`（contains/prerequisite/related/contrast）/`#+EXPERIMENTS`，`#+DOC_FORMAT: org` 示范 ADR-047；路径布局 `<version>/<lang>/<id>.org`。
2. **build-concepts-graph.mjs fail-closed 校验生成器**：ID 唯一＝文件名、翻译 RELATIONS 结构一致、悬空关系目标、contains/prerequisite DFS 无环、唯一 prerequisite 根 + 首路径连通、实验 CONCEPT↔EXPERIMENTS 双向回指、版本映射条目存在性；接入 package.json build 管道（map-graph 之后、astro 之前）。
3. **首条核心路径内容**：七概念 zh/en 双语（值与表达式→绑定与作用域→函数→闭包→共享状态→模块与能力边界 + v2 拆分产物 numbers-and-precision），v1+v2 演化（v2＝回退解析：v2 文件 ∪ 未改写 v1 文件，文件级继承）+ `version-maps.org` 显式 split 映射。正文人工审校，示例全部经 CLI 实跑核对（48/48，同基线 ea0a6a7 的 CLI 只读运行）。
4. **三类核心实验声明**（closure-sharing-isolation / macro-expansion / capability-denial，zh/en 双语，每实验 3 步骤，含 `#+RESET`/`#+INIT_ENV` 语义）；capability-denial 全命令序列实跑（save→caps eval→零授权拒绝→授予后成功）。
5. **tracked 生成数据** `public/data/concepts-graph.json`（重跑字节级确定）。

主会话独立复验：范围 grep 零越界（favicon/Base.astro/brand/ 等禁触面零触碰）；生成器 exit 0 计数吻合（7 概念/18 文件/边 v1:7 v2:8/3 实验/1 映射）且确定性重跑零漂移；**独立注入悬空 `prerequisite: ghost-concept-xyz` → 5 个校验错误 exit 1（含目标不存在/翻译分歧/连通性破坏），还原后 exit 0**。agent 侧 negative 证据另含环/重复 ID 及更全注入轮（23 错误全 fail-closed）。

## P6-b：实验运行协议（agent 交付，d1be16e 合并）

交付（5 commit，12 文件 +3570/−12，全在 langs/core、contribs/native/host、langs/mcp + Cargo.lock）：

1. **ExperimentSession**（`langs/core/src/experiment.rs`）：初始环境＝种子源码（创建期有界回放）或 zioge 镜像 restore（根按名绑定、不执行入口）互斥；步骤同一持久上下文求值（绑定/定义/宏/cell 跨步存续）；每步独立预算（fuel/墙钟/输出字节/深度 + 工作区配额）；会话隔离＝独立工作区与观察历史；重置＝同一条装配路径重建（`build_live` 创建与重置共用，修订/计数归零）；关闭后类型化拒绝。观察带来源修订标记 + value/output 双截断标记（非静默）。失败步骤不推进修订、副作用不回滚——重置是唯一恢复手段，不冒充事务性。harness 仅 `RunId::new` 收窄 `pub(crate)`（同一 id 空间，行为零变化）。
2. **受限 runner**（`contribs/native/host/src/runner.rs` + `zio-experiment-runner` 子进程入口）：一次会话＝一个子进程，语言代码不在服务进程求值。防线：setpgid 进程组（组 SIGKILL 无孤儿）、rlimits（CPU/NPROC/NOFILE/CORE，exec 前生效）、**env_clear 零白名单**、NDJSON 帧帽双向 + 进程输出帽、lifetime monitor 组杀兜底。宿主取消＝线程安全 CancelHandle（置标志+组杀），run 阻塞中可达。`ExitClass` 八类结构化（Completed/LanguageError/Cancelled/TimedOut/ProcessDied/OutputCap/ProtocolViolation/SessionDead），每次 run 记录 pid/预算/实际消耗/退出类别/信号。
3. **MCP experiment 七工具**（describe/create_session/run/observe/cancel/reset/close）：执行全部经受限 runner 子进程（不继承 SSR 环境/生产绑定）；run 在 worker 线程使 cancel 可达；runner 二进制经 `ZIO_EXPERIMENT_RUNNER` 或同目录定位，缺失类型化报错；工具描述如实声明边界（stdio 现状，远程归 P7A）。
4. **三类核心实验合同真实可执行**（计划 §7.2 底线）：闭包共享/隔离（步骤共享一会话、两会话互不影响、重置回准确初值、进程层同证）；宏展开（定义→展开→重定义→macroexpand 走新展开→重置后宏消失）；能力拒绝（会话层 + 进程 jail 内，授予后不回退宿主 FS）。

**故障注入证据（真实子进程，5/5）**：无任何 cooperative 预算的死循环由 4s lifetime 组杀兜底→`TimedOut`（进程防线独立于 fuel 的直接证明，回应「不能仅靠 cooperative fuel 约束不可抢占 native」红线）；`RLIMIT_CPU=1s`→SIGXCPU→`ProcessDied`+signal；组 SIGKILL 取消→`Cancelled`+signal=9、随后 run→`SessionDead` 结构化；8MB 观察载荷被帧帽/输出帽拦下→`OutputCap` 无完整载荷出进程；对端 exit(2)→`ProcessDied` 无 panic。环境零共享：主进程注入带 pid 独特变量，对端 `/usr/bin/env` 直接回显——主进程变量与秘密值均不出现。

主会话独立复验：范围 grep 零越界（apps/site、docs/plan、CHANGELOG、langs/core/src/image 零匹配）；harness/lib 接口改动逐行核对（+1 mod、+re-export、RunId 收窄注释，最小面）；experiment_contract 21 + runner_contract 17 + mcp_contract 15 独立实跑全绿。

## 合并树集成门

| 门 | 结果 |
| --- | --- |
| 8351f5e（含 P6-a）生成器门 | exit 0，字节级确定性 |
| d1be16e（含 P6-b）全量门 | **exit 0，81 套件 / 1049 passed / 0 failed**（`RUST_MIN_STACK=134217728 cargo test --workspace --all-features --exclude zio-lang`，主会话实跑、真实退出码入日志）。计数对账：1049 = 1005（P4 门）+ 21（experiment_contract）+ 17（runner_contract）+ 6（mcp_contract 扩展），精确吻合；status.md 1062 与门 1049 之差 = zio-lang 13 项（与 P4 期 1018/1005 差值一致，该 crate 因预存在 pyo3/libpython 缺口排除在门外但计入 `--list` 口径） |

## 未做与边界

- **MCP `seed_image` 透传客户端路径**：与计划 §8.3「客户端不能提供任意路径」存在偏差——本地 stdio 下客户端与启动器同信任域（ADR-048），runner 侧只读且经容器校验无逃逸；受信镜像集合白名单收敛**挂账进 P7A 远程接入**（远程边界前必须闭合，不静默缩小范围）。
- **RLIMIT_AS/OOM 注入仅 Linux**：Darwin 拒绝有限 RLIMIT_AS（zio-proc 既有平台事实），macOS 内存防线由 CPU rlimit+lifetime 兜底；Linux 合同已写好未实跑，挂账。
- **观察值序列化为有界 Display**：非完整 ValueRef codec（与 MCP 既有 value_json 同级）；opaque secret 句柄 Display 只出 `#<secret {id}>`，明文不进观察面。
- 概念页/实验页由现有 catch-all 路由承载，专用探索 UI/图谱可视化归 P8；浏览器端 Web Worker 执行归 P8/P9 前端切片（P6-b 交付的是服务端受限会话）。
- 实验会话无 pause/resume：ADR-048 冻结面本就不含，遵循而非缺口。
- 既有挂账不变：PostgreSQL 真实例集成（待网络环境）、钩子墙钟 timeout、P5-s2、issue #53。

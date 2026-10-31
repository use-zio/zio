# Loom:agent 框架设计合同

日期:2026-10-31。状态:**设计方向已确认**(与项目所有者讨论定稿);第 8 节
第 1 步(收敛宿主绑定)已实现并通过合同测试,其余步骤未开始——除第 1 步外
本文不声明任何已实现能力,能力状态以[特性矩阵](../../feature-matrix.md)为准。

上游:[project-direction](../../project-direction.md) 分工表;Groiz
`docs/self-learning-architecture.md` §2 分工表;[Zio 外部语言引擎适配合同](2026-10-19-zio-foreign-engine-adapter.md)。
设计参照:kli(kli.kleisli.io,协议即扩展、retractor、事务性热替换)、
DeepSeek 开源 harness(everything-is-a-plugin、append-only session log)。

## 1. 定位

- **Zio** = 语义独立的通用 Lisp。语言的展示与介绍(站点、示例、live demo)归 Zio。
- **Loom = agent 框架**,Zio 官方库,留在本仓 `libs/loom`;宿主/传输合同继续在
  `contribs/native/loom`。从"模型 harness"升格:拥有 agent 循环、会话与预算、
  受约束执行接口、插件与扩展机制。
- **Groiz** = 自学习应用:评估、路由、蒸馏、发布治理。消费 Zio 与 Loom,
  不再持有通用 agent 基建,也不在应用内复制第二套模型调用引擎。

## 2. 归属迁移表(实现前冻结,实现后逐条验收)

**下沉到 loom**(`groiz` 侧现路径 → loom 职责):

| 内容 | 现状 | 去向 |
|---|---|---|
| agent 循环及宿主绑定的参考实现 | `groiz/agent.zio`(prompt、提取、HTTP)+ `native/app/src/agent.rs`(第二套,回复契约不同) | `libs/loom` 参考绑定,groiz 只装配 grant/jail 参数 |
| prompt 模板与候选提取契约 | 三处散落(agent.zio / agent.rs AGENT_SYSTEM / `libs/loom/proposer.zio`) | loom 单点数据化(模板 + 解析器) |
| 候选沙箱执行器 | `native/learning/src/execution.rs` + `isolation.rs` | loom(受约束执行接口的实现本体) |
| run 状态机 | `runner_machine.rs`(纯数据边表)与 `runner.zio` 双实现 | loom 单点数据 |
| 通用错误词表 / 事件 / artifacts 机制 | `contracts.rs`、`events.rs`、`artifacts.rs` | loom |

**留在 groiz**(治理应用的产品本体,进 loom 会让 loom 失去框架身份):
evaluation 硬门槛、ensemble 路由/蒸馏、logic 三态治理、composition/lineage、
recipes、发布批准。

**待定**:`memory.rs`(经验事实库)倾向归 loom(学习应用与自学习 agent 都消费),
迁移时最终确认。

## 3. 扩展模型:L1–L4(库层先行,不碰语言核心)

- **L1 行为表**:agent 循环的决策点(route / validate / revise / stop /
  何为 candidate)从一张可替换的 map 取函数。Zio 无 atom/ref,行为表是
  per-session 数据,swap 发生在 turn 边界,旧表保留即回滚。状态本就是数据
  (session、账本都是 map),换函数引用即可保状态——无需 kli 的 pandoric closure。
- **L2 插件协议**:`defplugin` 声明 manifest(kind / transport / provides /
  requires / install / retract)。扩展单元是"贡献 + retractor":`retract`
  必须 drain 干净该插件安装的一切,用合同测试验证。注:VM 内部已有
  `GenericFunction::add_method`(`zos/gf.rs`)但未暴露为 Zio 形式;若需要
  方法级贡献,以宿主原语小步暴露,**不因此宣称 MOP**。
- **L3 事务性安装**:validate → smoke-test → swap → rollback;故障屏障 =
  `try/catch any` + 预算账本(kli condition-system barrier 的对应物)。
  插件由启动器授权加载,是受信代码;**候选永远不能安装或触达插件**。
- **L4 语言级 MOP**:远期方向,独立 ADR,与 loom 落地解耦。L1–L3 在用户空间
  已闭合"动态修改行为"需求;自学习应用修改 agent 行为的闭环用数据即可完成。

## 4. 插件协议与三级传输(跨语言)

原则:**扩展性来自传输合同,不来自语言**。插件可由 Zio、TS/JS、Python、Rust
等实现,manifest 与行为契约一致。插件协议是[引擎适配合同](2026-10-19-zio-foreign-engine-adapter.md)
之上的一个消费 profile,不另起第二套传输。

| 层级 | 形态 | 语言 | 隔离 | 场景 |
|---|---|---|---|---|
| T0 | in-process `defmodule` | Zio | 宿主授权(现有模块机制) | 循环、策略、纯函数 |
| T1 | in-process realm(QuickJS) | TS/JS | 无宿主能力,显式桥接(`contribs/native/js`) | 工具、转换器 |
| T2 | sidecar(引擎适配合同 sidecar transport) | 任意(Py/RS/Go…) | 进程 jail(Linux namespaces;能力缺失时诚实拒绝) | provider 适配、重计算 |

传输:NDJSON 帧(groiz worker 已验证)或 ACP(`libs/loom/acp.zio` 已有,
JSON-RPC 2.0 / Content-Length stdio),版本化。

## 4b. 外部 agent 适配器(T2 的第一个真实载荷)

loom 管理与迁移其他 agent(amp、codex、claude、gemini 等):适配器是数据
(manifest,`agents.json`),三种接入模式共用一个 ask 面
(`libs/loom/external.zio`):

| 模式 | 语义 | 会话归属 |
|---|---|---|
| `:subprocess` | 一次性子 agent:spawn 授予的 sidecar,NDJSON stdout(codex exec --json、claude -p stream-json 同形),按 manifest 的 `field` 取回复 | 无(单任务) |
| `:acp` | agent 是 ACP 服务端(Content-Length JSON-RPC over stdio);loom 为客户端:initialize → session/new → session/prompt,收集 agent_message_chunk | agent 拥有,loom 持 sessionId |
| `:relay` | loom 作为前端转接:每回合经 resume 命令模板转发,session id 由 agent 自己报告并记入 journal | agent 完全拥有,loom 只记录 |

底座:宿主新增 `host/sidecar-start`——可执行文件由启动器 `--app-sidecar`
逐个授予,不走 jail(外部 agent 需要自己的运行时与家目录),但 setpgid、
rlimits、NDJSON/CL 帧合同全部生效;非授予路径是拒绝,不是降权执行。
macOS 缺口(诚实记录):RLIMIT_AS 不接受有限值(EINVAL),地址空间上限是
Linux-only,`launch()` 以 cfg 区分;CPU/NPROC/NOFILE 与输出字节封顶在两侧
都生效。证据:`contribs/native/host/tests/sidecar_probe.rs`。

计量与证据:外部 agent 的成本在 loom 侧不可观测 → 预算 hold 每次 settle
unknown(账本记录"无法定价"而非假装免费);transcript 进 journal。
前端:`loom agents`、`loom ask --agent`、`loom chat --agent`。离线验收:
`apps/loom/tools/mock-agent-cli.py`(NDJSON + relay 续话)与
`mock-acp-agent.py`(CL JSON-RPC)三模式 smoke 通过(2026-10-31)。

**真实 CLI 校准(2026-10-31)**:omp v18.14.0 传输层已对真实输出校准——
`-p --mode json` 即 NDJSON 事件流(session 事件带 id、回复在
`message.content[].text`),manifest 用 `filter-field`/`filter-value`
把回复扫描限定在 assistant 帧(被杀回合的 prompt 回声不得当答案;
合同 4 项锁定)。live 文本往返被环境阻塞:omp 的模型后端
(10.25.7.127:3210)连接拒绝;claude 安装损坏(native binary 缺失);
codex 登录过期(401)。三者都不是 loom 侧问题,后端恢复后一条
`loom ask` 即可闭环。

## 5. provider 即插件;成熟库的边界

- 内置 Zio OpenAI 兼容适配(`session/http-json` 路径下的 `session--http-json` / `model-respond`,约 40 行)
  保留为零依赖默认与合同参照实现,loom 不重复实现各 provider 细节。
- 其它 provider 走 T2 sidecar,用各语言成熟适配(litellm、Vercel AI SDK、
  async-openai 等)。
- **预算与权威保持在缝上**:reserve/settle 永远在 Zio 侧账本;sidecar 必须在
  结果帧回带 usage(`:cost_micros`);缺失按"无观察"纪律 settle unknown——
  现有 0-cost 纪律直接覆盖此情形。密钥走 secret-env 引用,值只进入宿主显式
  授权的 sidecar 环境,不进候选上下文。

## 6. session log(参照 DeepSeek harness)

append-only 事件流作为唯一事实源:resume / fork / replay / telemetry 均从它
派生;groiz `events.zio` 的思路统一为 loom 一等抽象。开放:事件 schema 的
版本化细节。

## 7. 前端与展示(全部归 Zio)

Loom 作为 agent 框架需要自己的门面,三层前端共用 `libs/loom`:

- **CLI**(`apps/loom/main.zio`):`chat`(预算账本上的交互会话)、`run`
  (一次性 agent 循环,candidate 参考绑定装配)、`serve`(本地 HTTP 面,
  仅回环地址;容器部署例外 —— 启动器授予 env 名 `LOOM_PUBLIC_BIND=1`
  时才允许非回环绑定,裁决仍在启动器)。启动器 `apps/loom/loom` 是
  权限唯一裁决点,合同同 groiz 启动器。
- **Web**(`apps/loom/web/` + `serve`):`GET /` 会话控制台、
  `POST /api/chat` 走同一预算会话(会话携带 `ui/tool-spec`,回复可携带
  hiccup 数据块,见 [agent 渲染合同](2026-10-31-agent-ui-rendering.md))、
  `GET /api/health` 探活。候选 diff
  视图与 transcript 渲染是后续项(候选代码展示归 zio)。
- **Emacs**(`apps/loom/emacs/loom.el`):`loom-chat`(comint)、
  `loom-run`、`loom-serve`。
- **容器部署**(`apps/loom/Dockerfile` + `docker/entrypoint.sh`):
  zio-cli 按 `Dockerfile.zio` 同配方在镜像内构建,入口脚本从 env 写
  provider.json(键值不落盘,只写 env 名),默认指向镜像内捆绑的 mock
  上游,`LOOM_LLM_BASEURL/LOOM_LLM_MODEL/LOOM_LLM_API_KEY` 切真实端点。

- **展示与介绍**:Zio 站点新增 Loom/agent 展示与介绍;kli 式 live demo
  (页面内现场改 Zio 代码并实时渲染)为目标形态,分步交付。

## 7b. Zio 化路线(groiz 的 Rust 面退役计划)

groiz 里的 Rust 分两类,处置不同:

1. **语言的可信宿主**(zio 的 `langs/core` 引导与 VM、`contribs/native/host`
   的事务/进程/隔离/制品原语)——按 zio 的设计定位永远留在 Rust。zio 化
   **不是**把它们重写成 Zio。
2. **grove / grove-app 两个 crate**——迁移期参考实现(其 lib.rs 自述),
   与 Zio 面是同一合同的两套实现,这是 groiz AGENTS.md 点名的最大风险。
   退役分四步:

| 步 | 内容 | 判据 |
|---|---|---|
| R1 | 双面收敛:两边都有的合同(runner_machine、coordinator、checkpoint、store、contracts)以 Zio 侧为 canonical,Rust 侧冻结不再演进 | 改合同只改一处 |
| R2 | 只在 Rust 面存在的功能迁 Zio 业务层:compare 的真实协议评价、approve/decline 落库、logic 三态、ensemble/composition/lineage | `main.zio` 的 compare/select/approve 从渲染占位变成真实记录 |
| R3 | `memory.rs`(经验事实库)迁 loom(§2 待定项转正) | loom 拥有经验库,groiz 消费 |
| R4 | 退役 grove/grove-app 中与 host 原语重复的第二套实现(execution/isolation/worker 的宿主语义对应 `contribs/native/host` 原语);grove 中确属治理本体的部分按 R2 迁完后随之退役 | groiz 仓只剩 Zio 面与启动器 |

验收纪律沿用 groiz AGENTS.md:每步以真实入口实跑为据,不以 cargo test
通过冒称闭环。

## 8. 落地顺序

1. **收敛宿主绑定**(已确认的第一步,纯收敛、无新设计)— **已实现
   (2026-10-31)**:`libs/loom/candidate.zio` 提供 `harness-complete` /
   `harness-execute-zio` 参考实现与候选提取契约——JSON `{"source": ...}` 与
   fenced block 双认,JSON 优先,解析确定性;groiz `agent.zio` 变薄为配置 +
   装配,grove-app 的 agent host 携带 Rust 镜像,两侧案例表逐条对拍。证据:
   `langs/cli/tests/libs/candidate.zio` 合同(26 项)+ grove-app 镜像单元
   测试与脚本化 ModelHost 合同。真实启动器路径(Linux jail)实跑仍待验收。
2. **L1 行为表 — 已实现(2026-10-31)**:`agent-run [task behavior]`,
   行为表数据 `{:complete :execute :extract :revise :candidate? :price
   :max-turns}`,必填缺失拒绝;`set!` 全局注入从 apps/loom 与 groiz
   装配层移除,装配层直接构造行为表。命名同步收敛:导出裸名、私有前缀
   = 模块名(candidate--/session--/external--/proposer--/acp--)。证据:
   `langs/cli/tests/libs/agent.zio` 合同(重试/天花板/必填拒绝/:price
   钩子/自定义 candidate?)。
3. L2/L3:`defplugin` + 安装事务 + retractor 合同测试。
4. **T2 sidecar 与外部 agent 适配器(已实现,2026-10-31)**:`host/sidecar-start`
   底座(启动器逐个授予、无 jail、rlimits/帧合同保留)+ `libs/loom/external.zio`
   三模式 ask 面(subprocess/acp/relay)+ `loom agents/ask/chat --agent` 前端;
   离线 smoke 三模式全通过。首个真实 provider 适配(litellm sidecar)仍是后续项。
5. 展示页与介绍。
6. **前端 v1(已实现,2026-10-31)**:`apps/loom` CLI(chat/run/serve)+
   web 控制台 + `loom.el`,离线 smoke 以脚本化上游全通过;Emacs 侧待装有
   emacs 的环境验收。

**开放问题**:`memory.rs` 归属;session log schema;T1 QuickJS 桥接的能力
授予形状。

## 追记(2026-10-31 下午):教学端口与函数执行实况

SICP 审核(spec:2026-10-31-sicp-review-zio-loom-groiz.md §2.3)的 M1–M4 全部落地:

- **M2** `observer.rs` 教学端口(TeachingCall/TeachingReturn,实参按上限渲染),
  eval.rs/bytecode.rs 双路径发射(顺带补齐 TailCall/Return);宿主侧 TeachingRing
  只在启动器授予 `LOOM_TEACH_MODULES` 时装配(`contribs/native/host/src/teach.rs`)。
- **M3** `host/trace-since` 游标合同与 grove `/api/events` 一致;serve 增加
  `GET /api/trace`(CORS 仅授予落地页)、`POST /api/run`、`GET /api/source`(读根内)。
- **M4** web 控制台"函数执行实况"面板;groiz 落地页 04 章为第二个消费者
  (REPLAY 真实离线 trace + LIVE 轮询本控制台)。
- 部署:loom.lszio.space 已上线 teach:true,`/api/run`+`/api/trace` 线上验收通过
  (容器内 jail 以 capability-denied 诚实拒绝,循环修订两轮耗尽——trace 如实呈现)。


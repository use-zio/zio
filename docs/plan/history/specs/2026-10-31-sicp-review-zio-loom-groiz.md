# SICP 视角审核:zio / loom / groiz 的架构与命名

日期:2026-10-31。性质:**评审**,不声明任何新能力;引用的事实均有 `文件:行号`
出处,由三路并行探查(zio 核心 / loom 框架 / groiz 应用)取得。设计参照:
SICP(抽象屏障 §2.1、数据导向程序设计 §2.4/3.3.7、赋值与时间 §3.1、流 §3.5、
元语言抽象第 4 章);命名惯例:Common Lisp(包系统、`make-*`、谓词 `-p`)
与 Clojure(`?`/`!`/kebab-case/ns 限定)。

## 1. 总评

语言核心(zio)的架构与命名已经是教科书级的 Lisp 实践,问题不在"语言风格
不舒适",而在三个具体的结构点上,均可精确命名:

1. **groiz 双实现**(最大):两套代码写同一个 `grove.db`,同步靠人工纪律。
2. **loom 的 `set!` 依赖注入**:spec L1 行为表未落地,`agent-run` 读自由变量。
3. **loom 命名三套前缀并存 + 私有名被导出**。

"实时函数执行位置展示"所需的观测面已有一半(observer 端口设计正确),
缺的是实参、Return/TailCall 事件、字节码路径事件与一个游标端点——
四步(M1–M4)可补齐,不需要推翻任何现有设计。

## 2. SICP 架构审核

### 2.1 站得住的设计(应保留,不因重构动摇)

| 设计 | 出处 | SICP 对应 |
|---|---|---|
| 三个执行面:树遍历(trampoline TCO)+ 字节码 VM(编译器本身是 zio 写的,`bytecode.rs:283` 自举)+ zio 写的元循环 evaluator(显式状态机,`assets/interpreter/evaluator.zio:833-856`) | `langs/core/src/eval.rs:165-176`、`interpreter.rs:22-35` | 第 4/5 章完整实践;eval/apply 分离 |
| eval 循环不感知 ZOS 对象,只经 `zos::apply::try_apply` 协议 | `zos/apply.rs:1-5` | 抽象屏障(§2.1) |
| Observer 是 evaluator 上的端口,opt-in、默认零开销、与 fuel/deadline/cancel 同端口;trace 纪律 "never a value dump" | `observer.rs:1-21, 66-74` | 观测与求值分离;证据不随数据增长 |
| runner 状态机是数据(边表 map,Rust 侧 const EDGES 同构) | `groiz/runner.zio:5-9`、`runner_machine.rs:23-35` | 数据导向程序设计(§2.4.3) |
| 预算账本是纯数据 + 纯函数转移 `{:ledger … :result …}` | `libs/loom/session.zio:84-109` | 状态即数据(§3.1 函数式分支) |
| append-only 事件表 + 游标读 | `groiz/store.zio:807-832`、`api.zio:585-588` | 流(§3.5),也是 spec §6 session log 的正确形状 |

### 2.2 三个结构性问题

**F1(groiz,最大):双实现使抽象屏障退化为"合同两份 + 人工对齐"。**
`runner/coordinator/checkpoint/store/contracts/events/artifacts/HTTP` 在
Rust(grove、grove-app)与 Zio 两侧各实现一遍,写同一个 SQLite 库;
`codec.zio:2` 的字段序表甚至自述是"historical serde struct order"——
Zio 侧在镜像 Rust 的结构体。spec §7b 的 R1–R4 退役计划方向正确,
本审核补充一条判据:**R1 的完成标志是"合同定义只剩一处可改"**,即
边表、错误词表、事件 schema、codec 字段序从"两侧镜像的代码"变成
"单点数据,两侧消费"(Zio 侧为 canonical,Rust 侧冻结)。这正是
SICP 数据导向的本意:新类型/新状态 = 往表里加一行,而不是改两个实现。

**F2(loom):依赖注入用 `set!` 可变全局,spec L1 未落地。**
`agent-run`(`libs/loom/agent.zio:56-72`)读两个自由变量
`harness-complete` / `harness-execute-zio`,它们由调用方
(`apps/loom/oneshot.zio:33-51`、`groiz/agent.zio:70-93`)先 `def nil`
再 `set!` 装入,跑完清回。同一个表达式在不同时刻求值出不同行为——
SICP §3.1 对赋值的完整警告适用于此;且 L1(spec §3)明确要求行为表
作为数据参数化。修法就是 spec 第 8 节第 2 步:

```zio
(defn agent-run [task behavior]   ; {:complete f :execute f :price f :max-turns n}
  ...)
```

行为表是 per-session 数据,换函数引用即保状态(SICP:换表不改循环)。
它同时是 L2 `defplugin` 的地基:插件 = 向行为表贡献条目 + retractor。
顺带补一个漏洞:**`agent-run`/`run` 路径目前不经过预算账本**
(账本只在 chat/serve/ask 路径),行为表加 `:price` 钩子即可闭合。

**F3(loom 内部小重复):** `external.zio` 的 ACP 模式自写了一个精简
JSON-RPC 循环(`loom--acp-request`,external.zio:214-235)而不复用
同库 `acp.zio` 的 client(`acp--client-*` 全套已存在)——这是 F1 同一种
病在更小尺度上的复发;`loom--key/get/require/contains` 四个助手在
candidate/session/external 三处各有一份(文件头声明"self-contained"
是有意取舍,可接受,但应配合 §3 的 export 修整一起收敛)。

### 2.3 观测面:离"实时函数执行位置"差四件事

现状(`observer.rs`、`eval.rs`、`harness.rs`):

- Call 事件有**符号名 + span(行列)**,同步发射,自定义 Observer 即可实时消费;
- 但 (a) detail 明确不含实参("never a value dump",observer.rs:66-74);
  (b) `TailCall`/`Return` 定义了却全仓无发射点;(c) 字节码路径
  (`bytecode::invoke_function`)不发任何事件;(d) harness 级事件封装
  自述是半成品("Slice 3 item",harness.rs:101-103);(e) `serve`
  只有一次性 fetch,无 SSE/WS。
- 现成可用:`host/evaluate-isolated` 的结果信封已带 `:traces`(kind+span)
  与 `:steps`(execution.rs:969-1050)——"执行到了哪个函数哪一行"今天就能展示。

实施路径(尊重 "never a value dump" 纪律,不破坏证据 trace):

| 步 | 内容 | 改动面 |
|---|---|---|
| M1 | 落地页先用 `:traces`(kind+span)做**位置展示** | 零 VM 改动 |
| M2 | 新增**教学观测器**:第二个端口,显式 opt-in,事件携带实参(尺寸/深度上限,超限截断标注);发射点在 `eval.rs` apply 路径,顺带补 `TailCall`/`Return` | eval.rs 小改 + 新 Observer 实现;证据 trace 保持无值 |
| M3 | `serve` 增加 `GET /api/trace?after=N` 游标端点(环形缓冲),与 groiz `/api/events` 同形状;200ms 轮询即"实时",不需要 WS/SSE | serve.zio |
| M4 | 前端面板:源码 span 高亮 + 调用栈(带实参)+ 阶段带 + 时间轴(原型已做,见 §5) | web |

> **实现状态(2026-10-31,M1–M4 已落地)**:M2 教学观测器 = `observer.rs` 第二端口
> (TeachingCall/TeachingReturn,TEACH_* 上限,截断标注)+ eval.rs/bytecode.rs 发射点
> (TailCall/Return 两条路径都补齐);宿主侧 TeachingRing(`contribs/native/host/src/teach.rs`,
> 2000 事件环形缓冲 + dropped 计数),授权 = 启动器授予 `LOOM_TEACH_MODULES` 环境名;
> M3 = `host/trace-since`(游标合同同 grove /api/events)+ serve `GET /api/trace`
> (CORS 仅授予 groiz 落地页)+ `POST /api/run` + `GET /api/source`(读根内);
> M4 = apps/loom/web 函数执行实况面板 + 落地页 04(REPLAY 嵌入真实离线 trace + LIVE 轮询)。
> 白名单边界:教学端口按**调用方模块名**过滤——agent.zio 的循环可见,凭据流经的模块在端口外。
> 线上验收:loom.lszio.space(teach:true + run/trace/source)已通过。

SICP 语义:M2 是"另一个消费者开另一个端口",端口模型本来就允许;
证据 trace(无值)与服务 trace(带值、有上限)是两个合同,互不污染。

## 3. 命名与风格审核(对照 CL/Clojure)

### 3.1 已达标(全仓证据,核心层基本不需要动)

kebab-case;谓词 `?`(`nil?` `zero?` `str-contains?`);副作用 `!`
(`set!` `send!` `buffer-set!`);转换 `->`(`char->integer`);`def*` 族
(`defn defmacro defclass defgeneric defmethod defpackage defstruct defprotocol`);
耳罩变量(`*next-method*` `*packages*`);`make-*` 构造(`make-instance`
`make-entity`);私有 `ns--name` 双连字符;`ns/name` 限定调用
(`host/db-query` `interpreter/env`);CL 血统(`car/cdr` `defclass`
`with-handlers` `restart-case` `unwind-protect` `call-next-method`
before/after/around 方法组合 + C3)+ Clojure 血统(`defn` `loop/recur`
`->/->>` `dissoc` `reduce-kv` `get-in`)。zio 是少见的把两派惯例各取所长的
新语言,core.zio 与 zos 的书写质量很高。

### 3.2 问题清单(全部有真实出处)

1. **导出的名字带"私有"前缀**:loom 六个模块的 export 名单几乎全是
   `--` 名(`loom--candidate-extract` 等;`acp.zio:580-597` 一次导出
   45 个 `acp--`)。CL/Clojure 惯例:**命名空间本身就是前缀,公共 API
   不带包前缀;`--` 留给真内部**。语言已支持 `(require :libs.loom.session)`
   + `(session/settle …)` 调用形式。
2. **同一库里三套前缀**:`loom--`(candidate/session/external)、
   `acp--`(acp)、`llm--`(proposer,ADR-016 化石)+ 应用层 `loom-app--`。
   规则应统一为:**私有前缀 = 模块名**。
3. **谓词后缀不一致**:`acp--has-key`、`loom--contains`(谓词无 `?`),
   对照 `acp--correlate-pending?`、`loom--budget-cancelled?`。
4. **构造器三种写法**:`loom--budget-new` / `acp--q-make` /
   `make-llm-proposer` 并存;统一 `make-*`(与 `make-instance` 一致)。
5. **`proposer.zio` 全文件没有 export 形**——模块默认不导出任何东西,
   现状是漏写而非设计。
6. **spec 措辞**:spec §4 说 T0 是 "in-process `defmodule`"——语言里没有
   `defmodule`,只有 `module/require/export`,文档应对齐。

### 3.3 重命名对照表(loom,建议随 L1 一次做掉)

| 现名 | 建议名 | 说明 |
|---|---|---|
| `loom--candidate-extract` / `loom--candidate-prompt`(export) | `candidate-extract` / `candidate-prompt` | 公共 API 去前缀 |
| `loom--complete-binding` / `loom--execute-binding`(export) | `make-complete-binding` / `make-execute-binding` | CL `make-*` |
| `loom--budget-new` | `make-budget` | 同上 |
| `loom--reserve` / `loom--settle`(export) | `reserve` / `settle` | 调用侧 `session/settle` |
| `acp--has-key`、`loom--contains` | `acp--has-key?`、`contains?`(或 `member?`) | 谓词后缀 |
| `acp--q-make` / `acp--q-push` / `acp--q-pop` | 保留(模块内部,前缀=模块名,正确) | — |
| `llm--*`(proposer.zio 全部) | `proposer--*` | 前缀=模块名 |
| `make-llm-proposer` | `make-proposer` | 去历史 ADR 名 |
| `loom--reserve-loom` / `loom--settle-loom`(external) | `external--reserve` / `external--settle` | 前缀=模块名,去重词 |
| `loom-app--*`(apps 层) | 保留 | 应用层前缀一致,正确 |

**类书写**:zio 的 `defclass/defgeneric/defmethod` 就是 CLOS(多分派、
CPL/C3、方法组合、`call-next-method`),语言层无需改;loom/groiz 现在
用 keyword map 表达记录是 Clojure 式"数据优先",**应当坚持**——
`defclass` 留给真正需要多分派的场景,记录类数据继续用 map
(SICP 的立场同样是"先问这是不是真的需要 dispatch 表之上的对象")。

## 4. loom:zio 为主、外挂语言插件

spec §4 的判断——**扩展性来自传输合同,不来自语言**——在 SICP 语境下
就是"扩展点定义在数据(表),不在语言本体",方向正确且已冻结。
现状盘点:T2 sidecar + 三模式外部 agent 适配器已实现并离线 smoke;
L1 行为表与 L2 `defplugin` 未实现(全仓 grep 无 `defplugin`)。

建议的顺序与形状:

1. **L1 先行**(最小、且顺手修 F2):`agent-run` 参数化行为表。
2. **L2 `defplugin` = 纯数据 manifest**(kind / transport / provides /
   requires / install / retract),与 `agents.json` 同构——插件即一行表,
   T0/Zio、T1/QuickJS、T2/sidecar 三行传输已由既有合同覆盖,不另起传输。
3. manifest 里 `retract` 的验收合同(drain 干净)沿用 groiz 的
   "以真实入口实跑为据"纪律。
4. **一个循环,多种语言**:agent 循环、账本、日志永远在 Zio 侧
   (预算与权威保持在缝上,spec §5 已写对);插件只是往行为表/manifest
   里注册的行。这是 SICP 数据导向的直接推论:新语言 = 新行,循环零修改。

## 5. 落地页:演示 / 原理 / 运行状态 / 函数执行实况

现状(`groiz/site/index.html`,875 行单文件静态页):已有 00 循环总览、
01 Playground(页面脚本模拟模型,页脚诚实声明)、02 原理四课。
缺的正是用户要的后两块:

- **03 运行状态(新)**:消费真实 `/api/health`(免角色,含 owner_epoch /
  scheduler_failure)、`/api/runs`、`/api/events`(游标轮询,与 `web/`
  控制台同法)。唯一部署侧决策:dokploy 需把静态页与 api.zio 放同源或开 CORS。
- **04 函数执行实况(新)**:trace `agent-run` 自己——左列 `agent.zio`
  真实源码按 observer span 高亮当前 form,右侧调用栈带实参,
  阶段带(进入/询问/提取/执行/修订/候选)+ 可点击时间轴;数据 = §2.3
  M1–M3 的 trace 合同;REPLAY 徽章保持落地页的诚实文化(原型即回放)。
- 同一个面板组件直接可搬进 `apps/loom/web` 当调试视图——**学习(落地页)
  与调试(控制台)是同一个 trace 合同的两个消费者**,符合"扩展状态"
  的定位。zio 站点(`apps/site`)已有 agent 实验页,继续承载语言演示,
  不与 groiz 落地页争职责。

原型:会话内交互原型已交付(源码高亮 + 带实参调用栈 + 阶段带 + 时间轴
回放,REPLAY 徽章)。

## 6. 建议落地顺序

| 序 | 事项 | 规模 | 依据 |
|---|---|---|---|
| 1 | L1 行为表(`agent-run` 参数化,补 `:price` 账本钩子) | 半天级 | F2;spec §8 第 2 步 |
| 2 | 命名收敛(export 裸名、前缀=模块名、`?`/`make-*` 统一),合同测试锁定 | 1 天级 | §3 |
| 3 | tracer M1→M2(先位置后实参),顺带补 TailCall/Return 事件 | VM 小改 | §2.3 |
| 4 | 落地页 03 运行状态(可先行)、04 函数执行实况(等 M3) | 前端 | §5 |
| 5 | groiz R1 合同数据化(边表/词表/schema 单点化) | 最大件 | F1;spec §7b 既定 |

## 7. 审核方法附注

事实来源:三路并行探查(zio `langs/core` + `libs/std` + `contribs`;
`libs/loom` + `apps/loom` + `contribs/native/loom`;groiz 全仓含 site 与
Rust 双面),关键承重点(agent-run 源码、serve 路由表、site 章节)经
主审直接复读核实。本文件不改动任何行为;落地顺序表(§6)中的 1、2
建议作为下一份实现 spec 的输入。

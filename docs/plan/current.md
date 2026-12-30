# 当前里程碑：M1（v0.1.0 通用编程底座）

> 总路线、阶段依赖与能力分层见 [roadmap.md](roadmap.md)。本文件是 M1 的活台账：工作包状态、IO/FFI 可用性门、ADR-094 采纳承诺、冲突与提案、风险登记；下半部分保留**历史证据**（旧范围原样留存，不回改）。语义决定见 [ADR](../design/adrs.org)；三轴状态口径见 [README.md](README.md#三轴状态口径)。

## 当前优先级：基础 AMOP 与首版交付并行

按[推进报告](amop-priority-report.md)分工。M1.3 优先覆盖已有分派、迁移与 Layer 交互的回归，先复用现有合同。M1 不新增语义或完整 AMOP 发行承诺。RC3 的独立运行结果属于旧修订；当前候选仍需按 §2 取证。下文带日期的进度是当时记录。

## 1. 版本与 edition

| 轴 | 载体 | 当前值 | 首版动作 |
| --- | --- | --- | --- |
| 发布版本 | [工作区清单](../../Cargo.toml) `[workspace.package] version` | `0.1.0-rc.3`（审查基线 `9ea5f3f`，不是 RC3 标签提交） | `v0.1.0` 是里程碑决定，只在专门的 release MR 由 `tools/bump-version.sh` bump |
| 包语义面 | 包声明 `(edition 1)`、`zio.lock` schema 3 的 `:edition` | `edition 1` | 首版保持 edition 1。语法与模块边界见 [ADR-002](../design/adrs.org#adr-002)、[ADR-013](../design/adrs.org#adr-013)，历史切换记录见 §1.1 |
| 破坏性变更 | 新增显式 Edition | 未发布 | 按 [ADR-026](../design/adrs.org#adr-026) 通过新 Edition 引入，附规范差值、双侧一致性用例与迁移说明 |

版本号不承担语义兼容承诺：升 minor 不等于语义破坏，语义破坏也不靠版本号表达。详见 [roadmap.md §1](roadmap.md#1-版本轴与-edition-轴)。

### 1.1 ADR-096/097 的一次性语法切换

[ADR-096 与 ADR-097（历史编号，现见 ADR-002）](../design/adrs.org#adr-002) 已采纳：ADR-096 批准 S1–S7（`defun`/`fn` 主面、统一括号参数表、`call` 入口、`get` 主面、文件头式模块等），ADR-097 收编其中原待决的**多 arity 表面与分派**与**Set／对象读取记法**两条，定为多分支参数表与读法唯一化。两者只批准**它们明确列举的语法方向**；冻结对其余新特性仍然有效，本条不是对开发基线的整体解冻。**ADR-096/097/098 迁移验收于 2026-12-14 在当时的修订完成（历史记录：完整发布档 12 gate PASS／0 FAIL／0 SKIP，末项 `test-self-host-raw` 亦通过）；2026-12-15 当前工作树进度另见 §9.1。该迁移验收不等同于 M1 退出；当前尚未对外发布、未提交，发布版本与 edition 均不变。**

模块边界按 [ADR-098（历史编号，现见 ADR-013）](../design/adrs.org#adr-013) 与 [R-MOD-14](../design/spec/10-modules.org) 验收，细化 S7，不新增 Edition 或冻结例外；语法切换已落盘，模块面（文件模块 18/18）已过并纳入本轮发布档。

切换状态记录（2026-12-14；以最新实跑为准）：

- *发布档验收（本轮）*：完整 `PATH="$PWD/target/tensor-098/bin:$PATH" just verify release` **12 gate PASS／0 FAIL／0 SKIP**，2597 测试通过／0 失败／5 默认忽略（workspace 2584 + 独立 Python 13；临时 CPU torch 2.15.0 环境），耗时 39.3 分钟。
- *该发布档覆盖的核心合同*：最新核心 contracts **1609**（含 `prelude_scope` 20 项），确保修正后的引擎根不泄漏脚本宏与函数；脚本宿主的 argv／exit 及 JS、Py native 仍按授权可用。
- *5 条默认忽略已全部单独复验通过*：预置 `core` canonical 1 例；官方 `more-itertools` 10.0.0 wheel **2 例**（`real_more_itertools_wheel_first_and_chunked` 与 `py_real_more_itertools_repacked_runs_offline`）；自举 2 例——末轮模块隔离修正后的 zio-core `just test-self-host-raw` **2 PASS／0 失败／0 忽略，耗时 10048.59 秒**，stage 1 编译程序与三阶段规范化制品逐字节一致。
- *切换前行为基线（历史记录）*：`ZIO_BENCH_SCALE=0.02 bash tools/bench.sh --domains --output target/reports/before-098.jsonl`，11/11 小样本通过；只作行为基线，不构成规模或性能验收。
- *wire v2（历史记录）*：两份已由临时源种子生成；临时入口已移除。
- *首轮集成失败（历史记录）*：`module_surface` 16/18、`fmt_contract` 7/7、核心 `surface_contract` 71/91。
- *自举一致性*：预置 `core`／`hof` 已正式用新 CLI compile，逐字节 `cmp` 一致（923012 B／23002 B）。
- *门禁与套件*：`just check` 4/4、286 单测；CLI 文件模块 18/18、`fmt` 7/7、`bundle` 18/18、镜像 19/19、核心 `surface` 91/91；三面 conformance 与 CLI conformance、Org 23/23、HTTP 10、流式／async／proc／TCP／TLS 等通过。
- *工具链与站点*：`just test-wasm`、`test-lsp`、`test-mcp`、`build-cli release-consistency`、`apps/site` 的 `bun run build` 与 `check:build-info` 通过；独立 LSP 协议 2/2（新旧路径正反例）与 C ABI 1/1 通过；`tools/project-status.sh --check` 通过；最终站点 Chromium 从模块页进入 Reader 正常，WASM 实跑打印 =[(1 2 3) [4 5] {:a 1} #(6 7)]=。
- *打包面*：`tools/build-registry-packs.sh --smoke-install` 三包 SHA、离线 frozen、MCP 通过。
- *性能旁证（非统计结论）*：最终 `accepted-098.jsonl` 与 before 11/11 返回一致；交错启动 6+6 次最新中位数 118 → 138.5 ms（旧基线有一次 403 ms 波动）——**只作风险信号，不作统计结论**。
- *边界与保留风险*：本次仅完成 ADR-096/097/098 迁移验收，**不等同于整个 M1 退出**；未对外发布、未提交；`paca` 沿用、未同步；交错启动中位数上行与旧基线波动仍作风险信号保留。
- *版本不动*：发布版本仍是开发基线 `0.0.1`，语义面仍是 `edition 1`。

模块正负例（合同与一致性用例照此写）：

| 方向 | 形态 | 判定 |
| --- | --- | --- |
| 正 | `(module app/server (require [app/util :as u]) (export [run]))` 后接 `(defun run () (u/helper))` | 头部是唯一字面第一 form；其后同级顶层 form 是体 |
| 正 | 无头脚本顶层 `(require [app/util :as u])` | 脚本/交互面顶层 require 有效 |
| 正 | `'(module M (require …))` | `quote` 数据不算模块声明，不建模块 |
| 负 | `(module app/util (export [run]) (defun run () 1))` | 旧包裹式（声明与体同一 form）→ 拒绝；体必须是头之后的同级顶层 form |
| 负 | 头部之后再次出现 `(module …)` | 第二头 → 拒绝 |
| 负 | `(do (module M (require …)) …)` | 头部被包裹（嵌套）→ 拒绝；头部须是文件第一 form |
| 负 | 体内出现 `(require …)`／`(export …)`／`(reexport …)` | 声明只属头部 → 拒绝 |
| 负 | 由宏展开后才成立的模块声明 | 头部必须是唯一字面第一 form → 在体执行前拒绝 |
| 负 | 无头文件被当作可导入模块 | 无头只是脚本/交互面，不是模块；`load` 无头脚本仍合法（文本拼接），但不产生模块 |
| 负 | REPL 会话中裸 `(module M …)` | 不能开关后续会话，须显式 require 文件 |

跨面验收（本轮发布档 12 gate PASS／0 FAIL／0 SKIP，明细见上方状态记录）：

| 面 | 验收点 |
| --- | --- |
| CLI | 头部形状错误在体执行前拒（类型化诊断与退出码）；无头脚本按脚本面执行且顶层 require 有效；`zio build` 按头部依赖收集；开发模式（REPL／`--watch`）替换失败仍可用原注册、已有引用不自动更新、无授权面扩张 |
| REPL | 持久会话显式 require 文件取模块；裸 module 不改变后续会话；模块不捕获 REPL 私有绑定；quote 数据不建模块；开发模式替换失败仍可用原注册、已有引用不自动更新、无授权面扩张 |
| 编译器 | 头部「唯一字面第一 form」判定在编译面与运行面结论一致；宏生成头部在编译面即拒；Rust reader 与 meta reader 读出同一形状 |
| bundle | 静态收集头部 `require` 依赖及其传递闭包；模块身份（包名、主版本、sha256、模块路径）与锁文件一致，缺依赖显式拒 |
| 工具 | `fmt` 幂等且不重排头部；语言服务按文件合同解析 require/export，诊断与 CLI 一致；包根不可逃逸校验与打包脚本同源 |

通则（只作用于上述已列举的语法方向）：

- **一次做完**：不留别名、不留双解析器、不留隐式回退、不以历史形状（Shape）兜底；旧实现随切换删除。
- **不加 edition 编号**：`edition 1` 仍是唯一语义面；本切换不走 ADR-095 的 Edition 通道。
- **同步面**：同一批改动内同步行为合同（改写旧期望）、工具链与打包脚本、示例与文档；只改实现而不同步合同视为未完成。
- **先于发行**：切换在普通 MR 落地并先行合入；release MR 只管版本与制品身份。
- **对外承诺**：切换前核实哪些程序与制品已被对外承诺；对已承诺者不得静默重解释，须先给出迁移或明确其解释不变。

代表性正负例（合同与一致性用例照此写）：

| 方向 | 形态 | 判定 |
| --- | --- | --- |
| 正 | `(defun f (x) …)`、`(defun g ((x) …) ((x y) …))`、`(fn () …)`、`(fn (() …) ((x) …))` | 单参数表与多分支两形制；零参分支以空表 `()` 开头 |
| 正 | `(defun f ([x y] z) …)` | **单参数表两参数**：首项 `[x y]` 是序列解构模式、`z` 是第二参数；首项不是圆括号列表，故不入分支形制 |
| 正 | `(let ((x 1) (y 2)) …)`、`(call f 1)`、`(get m :k)` | 成对绑定；`call` 取代 `funcall`；关键字不作调用头 |
| 正 | `[1 2]`、`{ :k 1 }`、`#(1 2)`、`#{Point :x 1 :y 2}` | Vector／Map／Set 读法唯一；对象构造语法只生成构造，不查类、不执行 |
| 正 | 固定数分支与 `&rest` 分支同时命中 | 固定数优先，且与分支书写顺序无关 |
| 负 | `(defun f ((x) …) y)` | 分支形制下每个元素必须是分支（以圆括号参数表开头），`y` 不是分支 → 拒绝 |
| 负 | 重复固定数分支、两条 `&rest` 分支、多分支内的 `&optional`/`&key` | 定义期类型化拒绝 |
| 负 | 实参数量不匹配任何分支；解构形状不匹配 | 类型化错误，不回退到更宽分支（`call`／`apply` 结论一致） |
| 负 | `#{Point :x}`、`#{Point "x" 1}`、`#{Point :x 1 :x 2}`、`#{}` | 奇数项／非 keyword 键／重复键／缺类名 → 拒绝 |

迁移门（切换同批必须全绿，缺一即视为未完成）：

| 门 | 内容 |
| --- | --- |
| 双 reader | Rust reader（`langs/core/src/reader/reader.rs`）与 meta reader（`langs/core/assets/interpreter/reader.zio`）对同一输入读出同一形状；旧 `#(…)` 向量拼法与旧 `#{…}` 集合拼法不再被任一面读出 |
| fmt | `langs/core/src/fmt.rs` 与 CLI `zio fmt` 幂等，且按新读法打印 |
| 编译自举 | `langs/core/assets/compiler/compiler.zio` 与 `langs/core/assets/interpreter/evaluator.zio`（meta 面）同步；三阶段自举固定点合同绿 |
| API／引用 | 公共 API 名与仓内引用（`defn`／`lambda`／`funcall`／关键字调用头／旧 `#(…)`／旧 `#{…}`）全量迁移，不留旧引用 |
| 打印 | Vector／Map／Set 往返形态固定；实例身份合同不变，但打印重读不保证恢复同一实例（ADR-097 决定 11） |
| 旧源码与制品防误读 | 旧源码在新 reader 下按新形显式拒绝或按迁移说明改写，不静默按旧义解释；旧字面量按来源迁移——旧 `#(1 2)` 无法凭裸文本与新 Set 读法区分，须在切换前依来源改写为 `[1 2]`，不得猜测，旧 `#{1 2}` 改为 `#(1 2)`；旧制品（wire／bundle／image）不得被新解释器误读，版本或摘要不符即显式拒绝 |
| 工具示例 | `docs/book/`、站点内容、`examples/`、CLI／LSP 文档与示例同批更新，示例在切换后的 CLI 上实跑 |

特殊形式收敛（ADR-096 切换后当前 62 臂；分步清单见 [`special-forms-migration.md`](special-forms-migration.md)）仍按 ADR-087 决定 7 作为**迁移**单独推进，不是本切换的门。

## 2. M1 退出条件与必达链

**退出条件（必达）**：在至少一个具名 Native 目标（首选 Linux x86_64）上，从发行归档干净安装，构建含锁依赖的多模块 CLI 项目并在断网条件复跑，在**无源码、无原缓存、无 checkout** 的另一台机器上运行；基础文件 IO 可靠（打开、读写、关闭、原子写与取消语义逐项成立）；外部宿主可下载 ADR-094 的 C SDK、编译链接并直接调用导出 v0.1 制品。质量门同时成立：生产入口共享单一 VM 语义，三阶段自举固定点正确，首版行为合同（Lisp-2、效应内核、模块与锁、三相等）保持绿。

首版必达链（[roadmap.md §4](roadmap.md#4-首版最小工程闭环必达链)）：

```
干净安装 → 多模块开发与诊断 → 锁依赖断网构建 → 独立分发异机运行
```

| 必达环节 | 已有源码、合同或历史记录（本轮实跑单列） | 缺口 |
| --- | --- | --- |
| 干净安装 | `acceptance_projects` 用 `--profile release` 装配 core 和 SDK，压缩后在仓库外解包 | 候选归档的下载、校验与安装证据 |
| 多模块开发与诊断 | `source_unit.rs` 和 `bundle.rs` 按导入方校验模块头、导入与转导出，`package_manager_contract` 覆盖源码和 `.zioc` 制品 | 复验候选工具的错误诊断与拒绝后无制品（R1） |
| 锁依赖断网构建 | `--app` 与脚本、构建共用 `project_graph`。`cli-tool` 在同一项目上移走锁或缓存、篡改摘要，再隔离网络冻结安装和构建 | 记录候选制品离线运行与锁字节对比（R2） |
| 独立分发异机运行 | 制品在同机实跑一致 | **无源码、无原缓存的异机实跑缺证据** |
| 基础可靠文件 IO | `FSOpen`、路径操作与文件流读写走 Native 磁盘队列；泛型方法内 `perform` 可在同一 VM 挂起；短写推进、零进度拒绝、部分失败保留进度、`:atomic` 取消清理有合同（Linux x86_64） | 已开始的系统调用不可抢占；候选归档与独立机器复跑（R7） |
| ADR-094 C 宿主 SDK | 核心发行工作流定义独立 SDK 归档和外部 C 探针 | 候选归档下载与外部复链，首次发布后保留头文件（R3） |

**按项声明的发行门（不宣称就不是首发阻断）**：并发 TLS/HTTP 服务、JS/Python/C 出站全套、macOS/Windows、Browser WASM/WASI、Rust 宿主嵌入。各自的合同与工程保留，宣称时按 [roadmap.md §4](roadmap.md#4-首版最小工程闭环必达链) 的证据要求验证；未宣称不得写成已支持。

完全脱离 Rust 的引导、运行和发行属于 v2.0；首发的可移植制品与嵌入合同为替换实现保留边界。

### 2.1 按项声明的前置（宣称该项时生效）

以下条件在旧计划中按「首版必做」登记过。按当前口径，除最后一条属于必达的 C SDK 面外，其余都是对应**声明项**的成立条件，不是全局首发阻断。

- **Windows Native 流打开**：当前在 Native 流打开时显式拒绝；要宣称 Windows，须补足与 Unix 相当的最终句柄约束（授权目录句柄执行打开与写入），并用 Windows 运行器核对正常读写、重解析点拒绝与 rename 两端约束。
- **WASI 流路径**：要宣称 WASI，须贯通发行 payload 的宿主包装，保持外侧 preopen 与内侧 grant 两道权限检查，并在目标平台从发行归档复跑运行时合同；产物产出依赖 checkout 的构建路径已由 ADR-118/R4 解决（见 §7.1 C7）。
- **目标特定外语制品**：现有外语锁只解析通用 vendored 闭包；要宣称目标特定 C 包装或 Python 原生扩展，须先确定目标、ABI 与完整依赖身份。纯 Python 复用通用归档，经显式授权的隔离导入会话消费锁定字节与标准库；缺包、摘要不符、未授权各自可测拒绝。
- **首个 C SDK 兼容基线**：首个已发布头文件与运行库共同验证；此后每次兼容改动复用**首个已发布头文件**重链接并运行（A4）。这一条属于必达的 C SDK 面。

## 3. 工作包台账

状态口径（2026-12-15 重标）：**部分（本轮实跑）** = 开发树本轮已跑定向合同或 `just verify release`，但仍有右列缺口；**部分（待候选复验）** = 有源码、合同或历史实跑，当前候选修订尚未复验；**按项声明（本轮未复验）** = 合同存在，只在宣称该项时复验；**未做** = 尚未实施。§9.1 是当前证据，§3.4 是任务列表；只有必达链与质量门决定首发，其余是宣称时才验的声明项。

| 工作包 | 状态 | 记录 | 剩余与首发要求 |
| --- | --- | --- | --- |
| M1.1 语言语义与 VM | 部分（迁移未做；S0 镜像校准完成） | Lisp-2 命名、惰性 initform、三相等、精确数值、槽五态有合同；间接 `perform` 子句中止与跨闭包 `&once` 恢复已修；`after` 退出钩子同帧执行（正常与 unwind 两条路径）；2026-12-15 新增 2 项间接 `perform` 回归（exit-hook 恢复与 native callback S1 边界）并完成特殊形式镜像校准（帮助表/`DISPATCH_ARMS` 补 `reexport` + 反向一致性合同）；62→18 分步迁移清单见 [`special-forms-migration.md`](special-forms-migration.md)（§9.1） | S1–S8 特殊形式迁移实施未开始（非首发硬门）；剩余间接 `perform` 限制见迁移文档；候选修订复验 |
| M1.2 编译、装载与自举 | 部分（自举本轮未复跑） | 12 月 12 日的程序行为失败已有后续证据。§1.1 记录 2026-12-14 `just test-self-host-raw` 两项通过，覆盖编译后程序行为与三阶段固定点（历史修订） | 在发行候选修订复验两项，核对生产入口不回退 Stage 0。引导子集与反射机制收缩按 §11 另验 |
| M1.3 对象与类型 | 部分（Stage 1 验收合同本轮通过；完整静态检查留 M2） | 基础 AMOP、五态槽、初始化与热替换回滚；`declare` 定向 16/16；12 月 15 日 `type_algebra_contract`、`protocol_contract`、`slot_type_contract`、`declare_contract` 定向合计 62 项通过（三面合同）；ADR-093 Stage 1 四项验收（类型代数/`type?`/`check-type`、协议、`defclass :type` 写入、`the`）均已有三面合同 | M1 只保留集成回归；完整流敏感检查、`typecheck`/`safety` 静态分析与类型证人在 M2 门验收 |
| M1.4 文件、流与 Reactor | 部分（本轮实跑） | `FSOpen`、路径操作与文件流读写接专用磁盘工作队列：同 VM 推进、取消、超时、迟到句柄关闭；`--app` 按授权根装配流式文件宿主（`VfsHost::new_mount_only` + `ScopedFsHost`）；编译方法通过 `vm_method` 进入调用方 VM 循环并保留类修订；短写/零进度/错误进度与取消清理有合同；12 月 15 日 `async_fs_open_contract` 20 项与 `io_async_open_contract` 7 项通过（含 `rename`/`:create-new`/flush/seek/close/`:atomic` 提交点与已开始写迟到结果；§9.1） | 首版不要求全部文件操作异步（P2 裁决见 §7.1 C6/ADR-117）；同步回退边界见 §4；已开始系统调用不可抢占；候选归档复跑（R7） |
| M1.5 网络与协议 | 按项声明（本轮定向复跑；不宣称） | 2026-12-15 定向复跑通过：宿主 `tcp_contract` 14、`tcp_dns_contract` 8、`tls_contract` 7、`http_io_contract` 9、resolver 许可 1；CLI `io_tcp_contract` 4、`io_tls_contract` 3、`http_contract` 10；验收服务应用实跑 PASS（§9.1）。历史实现含 TCP/TLS 原地升级（rustls ring-only，无 insecure 开关）、纯 Zio 流式 HTTP | 首版不宣称网络；`tcp-listen` 只接受数字 IP，无 Happy Eyeballs（命名连接按候选串行拨号，首个黑洞候选耗尽期限时不回退）；无并发 TLS 服务合同与 abandoned accept/connect 迟到结果直接合同；宣称时须在该目标补齐并复跑 |
| M1.6 对外库调用 | 按项声明（本轮定向复跑；不宣称） | 历史记录含锁定 vendored ESM、授权 Python 解释器桥、构建期类型化 C 包装（zlib `crc32`）；2026-12-15 补复合返回值句柄/字节回传合同并定向复跑（§9.1） | 首版不宣称 JS/Python 出站全套；宣称时仍须真实第三方包离线安装与断网运行；原生包装运行时装载 A6 明确不纳入首版（维持提议，§6） |
| M1.7 反向嵌入（C SDK 必达） | 部分（本机实跑，发行未闭环） | C 嵌入 SDK ABI 0.1 有 `struct_size` 协商、线程亲和、回调重入拒绝、panic 捕获合同。`tools/c-embed-archive-probe.sh` 从配对归档取 CLI、头、库和示例；12 月 15 日本机离线容器 consumer 实跑 PASS（含 ABI 拒绝、零授权拒绝、会话隔离与关闭拒绝） | 须验证真实下载的 SDK 与异机复链（R3）。Rust 宿主嵌入为声明项 |
| M1.8 工程交付（必达：cli-tool + SDK） | 部分（本机实跑，发行未闭环） | `module_identity_contract` 覆盖异目录启动与锁拒绝。`acceptance_projects` 从 release 归档运行工程；12 月 15 日本机 release 归档、断网冻结安装与隔离容器 `accept-cli-tool` PASS | 候选归档下载与异机运行仍须独立验收（R7）。服务与出站互操作按项声明 |

实施顺序：**K0 内核审定**（语义面与三个质量门）→ **B0 七域基线**（锁链、文件 IO、C 宿主 SDK、模块诊断、VM 语义、自举正确性、FFI 边界）→ 按证据重写或修复 → 发行。M1.1、M1.4、M1.7 的合同先行；M1.2 与 M1.3 在各自前置稳定后接力；声明项（Socket/TLS/HTTP、其余平台、全套出站 FFI）在必达链稳定后再按项复验。应用暂停扩功能，验收工程进入现有合同或 conformance 入口。历史清理、版本变更与对外发布走独立审批及 release 路径。

每包以**用户入口和失败路径的实跑证据**退出；合并前按 [基准方案](benchmarks.md) 测量冷启动、三阶段编译、续体捕获、长会话与流式 I/O，记录延迟、峰值 RSS、活跃句柄与缓冲上限。

必达行参与首发判定；标注「按项」的行只在宣称对应能力时验证，不宣称则保留合同、不阻断首发。

### 3.1 模块复核与推进顺序

以下是本轮复核的输入与验收顺序。执行结果以 §9 为准。首版沿用现有导入路径与 CLI。拟议模块名见 [ADR-100](../design/adrs.org#adr-100) 与[接口表](../design/repository-structure.org#io-modules)，没有采纳前不切换公开入口。

**K0 先钉住语言边界**。R-MOD-13/14 约束模块身份、显式导入、双槽与宏卫生，脚本顶层与模块头共用导入规格。R-LIB-15 约束流效应、禁止重入与清理，ADR-084 区分名字、授权与调用。宏化、原语上移与工具自举分别复用这些合同。首发考察可观察行为，特殊形式数量、Rust 行数与文件拆分均不作为退出指标。

**B0 后按依赖推进**。文件和包两条线可并行，C SDK 发行（R3）独立推进。两条线在同一个多模块 CLI 工程汇合。网络复用流合同，单独取证。以下验收是目标，已有合同名只标出复跑入口。

| 顺序与归属 | 要解决的问题 | 退出证据 |
| --- | --- | --- |
| 1A 流与资源 · M1.1 / M1.4 | `libs/zio/io.zio` 的 TCP `write-all` 循环推进，文件方法只发一次 `StreamWrite`。用可短写的处理器验证全写承诺，区分单次传输与全写。查明泛型调用能否挂起（R5） | `io_stream_contract` 增短读、部分写后继续、零进度、出错进度、跨块 UTF-8、装饰流的独占性；正常、异常、中止和取消各只清理一次。异步声明须经泛型与普通函数两条入口验同 VM 进展 |
| 1B 包与模块 · M1.8 | 先复用 `source_unit.rs` 的源码分类，再把 `language_parts` 的锁图构造与具体项目根选择分开。`app_context` 不可直接照搬脚本的 CWD 与搜索根。包身份、文件根、外语锁与引擎授权分别校验（R1、R2） | `package_manifest_contract`、`package_manager_contract`、`module_identity_contract`、`bundle_contract`；同一依赖的别名、传递边、同名不同主版本、缺边、错摘要与伪造同名根；从无关工作目录启动结果一致，普通无包脚本仍可运行 |
| 2A 文件与管道 · 依赖 1A | 分清 `with-file` 的路径获取、流读写与 `:atomic` 提交；进程关闭 stdin、等待退出与杀组回收分测。先解决数据完整性，异步覆盖范围见 §4、P2 | `io_async_open_contract`、`disk_queue_contract`、`authority_stream_contract`、`io_stream_contract`、`io_proc_contract`；跟踪迟到打开、路径越权、临时文件冲突、短写后失败、提交前后取消、管道背压与退出状态 |
| 2B 安装与制品 · 依赖 1B | 普通安装后断网冻结复装；区分清单校验、锁图对账、缓存审计与制品装载。构建时核实闭包，运行时不得借原项目补依赖 | 同一项目验缺锁、缺包、悬边、缓存篡改与错摘要，均在执行前拒绝，冻结失败不改锁；成功时核对锁字节、导入身份和结果 |
| 3 必达工程 · 依赖 2A、2B | 用 release 装配树运行 `acceptance_projects` 的 CLI 工程，另验 SDK（R3、R7） | 归档干净安装，流式文件处理、授权子进程与原子输出，独立制品在无源码、无缓存、无 checkout 的异机复跑；SDK 从发布归档编译链接调用 |
| 按项声明 · M1.5，复用 1A | `zio/http` 使用 `tcp-read-chunk` / `tcp-write-chunk`，专用入口成功不能证明泛型流可挂起。依次验证 TCP/DNS、TLS、HTTP 和并发服务 | §4 网络合同加真实服务工程；端点拒绝、取消后再接受、证书名错误、慢连接与并发进展、分块与截断、超限、畸形请求后继续服务、提前关闭正文无泄漏分别取证 |

**首版与后续提议分开执行**。首版保留 `zio/io`、`zio/http`、`zio/proc` 和现有包命令。新增路径待 [ADR-100](../design/adrs.org#adr-100) 至 [ADR-107](../design/adrs.org#adr-107) 中相应决定采纳后再切换。后续按[工程批次](roadmap.md#11-架构提议的实施顺序)先做身份校验和最小测试能力，拆库时同批检查类、泛型、宏定义域、单文件 `--module`、独立制品、文档及所有消费者。旧接口实跑不代替新合同。

### 3.2 下一批可独立验证的工作

K0、B0 后，先在现有入口完成下列工作。P0.1 的清点可并行，不以新语法或 Workspace 实现为前提。以下为本轮初始工作项，实跑结果见 [current.md §9.1](current.md)。

| 顺序 | 现有依据 | 下一项可验结果 |
| --- | --- | --- |
| 并行 A · M1.8 | 脚本和构建按输入目录，应用优先按 `--app-root`，共用锁图审计。应用不读 `ZIO_PATH`（R1、R2） | 一个含传递依赖的 CLI 工程，换工作目录后脚本、应用和打包选择同一锁定身份。缺边、错摘要和同名伪目录分别在执行前拒绝 |
| 并行 B · M1.4 | `libs/zio/io.zio` 文件 `write-all` 只提交一次 `StreamWrite`，`io_stream_contract` 已有拦截 `FSOpen` 的样例 | 以可短写处理器核对完整写入和错误进度，验证原子写失败不替换旧文件。普通调用、泛型挂起和同步文件面分别定性（R5、R6） |
| 并行 C · M1.7 | 外部 C SDK 仍缺正式发行归档证据（R3） | 外部工程只用下载归档中的头和库链接、调用并拒绝不兼容 ABI，不借用 checkout |
| 准备 P0.1 | `libs/rill/package.zio` 用旧模块记法与 runtime 范围，`libs/pkg/manifest.zio` 只接受包声明，`tools/package.sh` 整树复制，`tools/build-registry-packs.sh` 改写头 | 逐包列作者清单、实际模块、直接依赖、宿主要求、公开入口、构建目标和发行去向。先对照 Rill 与 NUMA 的开发和安装身份。旧版本约束单独核实，不借目录迁移改版本 |
| 汇合 · M1.8 | A、B、C 分别通过后走 §2 的归档验收 | 在 release 装配树运行 CLI 与 SDK 项目，异机无源码和原缓存复跑，保留失败样本与发行身份（R7） |

### 3.3 内部包与引导依赖盘点（2026-12-14，静态）

基于 `77d6360` 工作树的声明头、脚本 `load`、宿主调用和装配脚本。表中只列直接边。`tools/package.sh core` 复制 `libs` 整树，存在于发行树不等于声明了包依赖。`libs/rill/package.zio` 是下列库中唯一的作者清单。未引入 Workspace 语法或修改版本。

| 源码与入口 | 直接依赖、宿主要求 | 构建与发行去向 |
| --- | --- | --- |
| `rill/cli`，`rill-run` | 无模块导入，取参数用 `host/argv`。清单写 `rill.cli`、`>=0.7 <0.8`，与开发基线不一致 | 脚本目标，registry 安装名 `zio/rill/cli`。旧 runtime 范围和头名需分别裁决 |
| `numa/numeric`、`numa/vector`、`numa/tensor` | numeric 导入 vector。tensor 独立使用 `host/tensor-*`，真实后端另需 Python 环境 | `tools/build-registry-packs.sh` 给 NUMA 和 Rill 改写安装头，另改写 numeric 的 vector 导入。迁移须同时验证本地名与 `zio/numa/*` 的消费者 |
| `zio/io`、`zio/proc`、`zio/http`、`plugins/procs` | proc、http 直接导入 io。插件导入 io 和 proc。文件根、端点、进程可执行文件和环境授权均来自启动器 | 核心树源码。进程编排由应用选用，不能靠导入取得执行权限 |
| `std/{datalog,entity,pipeline,persistent}`、`zio/shape/cl`、`interop/js` | 无显式模块边。entity 用随机字节和摘要，JS 包装需要引擎 | 核心树源码。不能作为无权限 Prelude 的隐式初始化依赖 |
| `libs/pkg/manifest.zio`、`tools/zio/*.zio` | 校验器经 CLI 的 `package-manifest.zio` 编入，空模块根运行。索引检查读 registry，状态表读仓库和 stdin，符号地图用 `apropos` | CLI 引导校验、仓库检查、站点构建。项目代码不得替换工具校验器 |
| `apps/lsp/main.zio`、`apps/server/main.zio`、`contribs/platforms/esp32/fixture.zio` | LSP 用 stdio 及语法读取。server 显式 `load` 11 个同目录脚本，涉及资源、HTTP、会话、实验和 OIDC。板级夹具无模块导入 | 分别是 `tools/build.sh lsp` 的独立程序、应用宿主入口与板级测试输入。脚本拼接不提供模块导出隔离 |
| `langs/core/assets` | `vm/types.rs` 引用 reader、expand、evaluator、analyze、declare、compiler。`interpreter.rs` 也装配前三者。`lib.rs` 引用 core、hof 源码与 wire | 编入语言工具链。移除种子前须证明空缓存重建、三阶段固定点与编译后行为，保留编译器私有环境 |

**迁移判据**。先按 [路线图 §11](roadmap.md#11-架构提议的实施顺序) P0.1 对比源码、安装和归档中的同一导入，再裁决保留根、旧 Edition 和锁迁移。拆 Prelude 前须验证无授权启动。System Protocol 与测试替身先用现行 Handler 验证短写、假句柄拒绝和清理。MockFS 的共享内容与独立偏移、MockTime 的虚拟到期与真实期限分离，均待决策后另验。

工具自举按 §11 的消费者逐个替换。内省和 World 先证明只读无求值、修订失效和跨客户端权限隔离，再接语言服务。Zioge 恢复须重新授权外部资源。AMOP、渐进类型优化共享方法表与类纪元失效合同。多核先验证独立堆、消息可传递性和授权衰减，强制终止与崩溃隔离另用受监督进程验收。这些前置不改变 §7.2 提议状态。

### 3.4 当前进度与任务列表（2026-12-15 重标）

**进度重标**（与 §3、§9.1 一致；只承认开发树实跑，不把本地容器当发行证据）：

| 范围 | 当前标记 | 依据或未完成 |
| --- | --- | --- |
| 开发树本轮功能 | 已实跑（未提交） | 包与模块锁图、泛型方法挂起/恢复、磁盘队列与流进度、宏参数表三面、本机 C SDK 与 cli-tool 归档容器验收；见 §9.1 |
| M1 必达发行链 | 未闭环 | 候选修订的 release rehearsal、下载归档、下载 SDK、异机无源码/无缓存复跑均未完成 |
| M1 语言/编译/类型 | 部分 | 特殊形式当前 62（ADR-096 后）→18：迁移实施未开始，分步清单与 S0 镜像校准已完成，间接 `perform` 面有测试/限制记录；自举固定点本轮未复跑；ADR-093 Stage 1 验收合同本轮通过，完整静态检查留 M2 |
| M1.4 文件 IO | 部分（本轮实跑） | P2 已裁决（ADR-117）：首版不要求全部文件操作异步；同步回退边界与已开始系统调用不可抢占已由 `async_fs_open_contract` 20 项/`io_async_open_contract` 7 项覆盖；候选归档复跑未做 |
| M1.5/M1.6 按项能力 | 均本轮定向复跑、不宣称 | 不宣称即不阻断首发；M1.5 合同 56 项与验收服务实跑通过，但缺 Happy Eyeballs（命名连接串行拨号）、`tcp-listen` 仅数字 IP、并发 TLS 服务与迟到 accept/connect 直接合同；M1.6 复合返回句柄回传合同已补，真实第三方包离线安装与断网运行未复跑；A6 明确不纳入首版并维持提议 |
| ADR-099 自举工作包 | 部分/未做 | S1/S2/S3/S6 部分；S4/S5/S7 未做；不参与 M1 首发判定 |
| M2/M3/M4 后续 | 未开始（阶段切分已落盘） | 完整 AMOP/Assembly、静态检查、L1/L2/L3、工具链自举与无 Rust 自举属于后续阶段；阶段切分、前置证据与「合同 + 真实目标实跑后才可标记完成」规则见 [`m2-m4-plan.md`](m2-m4-plan.md) |

**任务列表**：已迁移到 Project Backlog.md CLI 项目（`backlog/`，配置 `backlog/config.yml`）；运行 `backlog task list --plain` 或 `backlog board` 查看。当前 8 项 To Do、11 项 Done（TASK-7、TASK-8、TASK-9、TASK-10、TASK-11、TASK-12、TASK-13、TASK-15、TASK-17、TASK-18、TASK-19），任务编号、优先级、依赖与验收标准由 Backlog CLI 管理，不在本文重复维护。

## 4. IO 首版可用性门

**必达**涵盖基础可靠文件 IO 与 ADR-094 相关面。**按项**只在宣称对应平台或能力时验证。开发树实跑记录见 §9，历史记录保留原日期。

首版 IO 的可用性以**逐操作**判定，不以整体印象判定。每行给出语义归属、取消语义、合同与历史证据状态；未达成的行要么补齐，要么在文档与错误里显式标注不支持，**不得静默退化为同步或走不同语义**。

跨操作的共同要求（对照成熟实现，不改变语义）：文件、管道、TCP/TLS 与 HTTP 体用同一组流操作并保留短读、部分写入与 EOF 的区别；读写有缓冲与可预测的容量上限，慢消费者以背压限制生产者；连接、读写分别有明确 deadline，错误可检查类别与已传输进度。参考 [Go io](https://go.dev/pkg/io/)、[Go net.Conn](https://go.dev/src/net/net.go?m=text) 与 [Tokio 文件 I/O 的阻塞与取消](https://docs.rs/tokio/latest/tokio/fs/#cancellation)。取消可能无法中止已进入内核的文件操作，因此验收覆盖迟到结果与提交顺序；原子 rename 是可见性提交点，崩溃持久性按实际同步合同验证。

| 操作面 | 同步/异步 | 取消与迟到语义 | 合同 | 证据状态 |
| --- | --- | --- | --- | --- |
| 文件打开 `FSOpen`（Native，必达） | 默认宿主的纤程根循环使用磁盘队列，`:create-new` 同步获取临时文件 | 迟到打开的描述符关闭，避免在取得临时路径与安装清理之间挂起 | `async_fs_open_contract`、`disk_queue_contract`、`authority_stream_contract` | 源码与合同 |
| 文件读写、stat、exists、list-dir、mkdir、remove（必达） | 默认 Native 宿主的纤程根循环提交到有界磁盘队列。同步边界：非纤程调用、宿主自装根处理器、处理器转发中的待交付退出、无异步后端、仅支持 open 的局部后端、退出钩子/取消 unwind 清理 | 工作线程取到已撤销请求时跳过；已经开始的系统调用不可抢占，迟到结果丢弃，已发生的写入无法撤回 | `io_async_open_contract`、`disk_queue_contract`、`async_fs_open_contract` | 本轮定向复跑（§9.1）；P2 裁决见 §7.1 C6 |
| `rename` 提交点（必达） | 始终同步，不进磁盘队列，避免提交点停在挂起之后 | rename 为原子写提交点；提交前取消/失败保旧并清理自己的临时文件，提交后只暴露完整新文件 | `async_fs_open_contract`、`authority_stream_contract`、`cli-tool` | 本轮合同（§9.1） |
| 泛型流与 `with-file`、`with-open`（必达） | 编译方法进入调用方 VM 循环。文件 flush、seek、close 仍同步（明文边界） | 独占句柄恰好关闭一次，释放后重入报 `continuation-reentered-released-resource` | `zos_contract`、`io_stream_contract`、`extent_contract`、`async_fs_open_contract` | 源码与合同；flush/seek/close 本轮合同（§9.1） |
| 原子写 `:atomic`（必达） | 同步以 `:create-new` 取得临时文件，临时内容写入按上述条件调度，`rename` 同步提交 | rename 为提交点。提交前取消或失败保旧并清理自己的临时文件，提交后只暴露完整新文件 | `cli-tool`、`authority_stream_contract`、`async_fs_open_contract` | 开发树验收见 §9；临时文件获取与提交点本轮合同 |
| app 模式文件面（必达） | 授权根与磁盘队列分别装配 | 未挂载路径与相对路径 `capability-denied` | `vfs_contract`、`mount_contract` | 历史记录（探针） |
| 子进程字节流（必达） | 异步，每子进程一线程 | 挂起读期间 close 立即杀组并回收；退出码/信号可查；取消的 `WriteStdin` 可能已写入；stderr 为封顶尾部 | `proc_stream_contract`、`io_proc_contract` | 历史记录；已删除旧 NDJSON `host/process-*` 面 |
| TCP 连接/监听/接受（按项） | 异步，readiness 驱动 | 取消挂起的 `accept` 后同监听器可接受下一条连接；取消即关 | `tcp_contract`、`tcp_dns_contract`、`io_tcp_contract` | 本轮定向复跑（不宣称）；`tcp-listen` 仅数字 IP |
| 命名端点 DNS（按项） | 宿主解析一次，逐候选授权 | 解析前未授权即拒；取消后迟到结果丢弃 | `tcp_dns_contract` | 本轮定向复跑（不宣称）；串行候选、无 Happy Eyeballs，解析失败无合同；空主机名/超 253 字节按 `invalid-input` 拒 |
| TLS 升级与读写（按项） | 原地升级同一 socket | 失败或取消则 socket id 消失；握手在请求期限内完成；无 insecure 开关 | `tls_contract`、`io_tls_contract` | 本轮定向复跑（不宣称）；名称验证失败为 `tls-verification-failed`；无并发 TLS 服务合同 |
| 流式 HTTP（按项） | 纯 Zio 实现，https 经 `tls-connect` | 慢客户端不阻塞同 VM 其他请求；正文 64 MiB 上限；畸形请求 400 后监听器继续服务 | `http_contract` | 本轮定向复跑（不宣称）；https 经 `tls-connect` 绑定 |
| WASI 文件权限（按项） | preopen **且** `--grant` 双门 | 拒绝后原文件仍完整；操作完成后目录无临时文件 | `bundle_contract` WASI 项（Wasmtime 29.0.1） | 历史记录（Wasmtime）；产出路径 2026-12-15 已不依赖 checkout（ADR-118），Node preview1 smoke 通过；宣称前仍须目标平台 Wasmtime 权限复跑 |
| WASI 制品产出（按项） | 安装树用预构建模板注入 payload，不调用 cargo、不依赖 checkout（ADR-118） | payload 位于 `__heap_end` 之上，运行时校验区域与 FNV-1a 校验和，违例失败关闭 | `bundle_contract` installed/no-cargo 与 heap-allocation 合同 | 本轮定向复跑（§9.1）；WASI 仍按项未宣称 |

必达行的未闭合项对应 R5、R6；WASI 行仍按项未宣称（产出路径已由 R4/ADR-118 解决，运行时权限与目标实跑未复跑）。

## 5. FFI 首版可用性门

分类：**必达** = ADR-094 C 宿主 SDK 直接调用；**按项** = JS/Python/C 出站、Rust 宿主嵌入等，只在宣称时验证。历史记录与 2026-12-15 本轮定向复跑分开标注；按项能力不作为首发声明。

### 5.1 出站（Zio 调外部）

| 路径 | 形态 | 边界 | 合同与证据 |
| --- | --- | --- | --- |
| JS | 锁定 vendored ESM，按 npm 摘要校验 | 仅 vendored ESM 与授权解释器可走；任意系统搜索路径与裸函数签名不在首版 | `package_manager_contract` 外语定向 15 项（本轮，含复合返回句柄回传离线合同）、`collection_interop_contract` 19 项、`handle_interop_contract` 12 项；lodash-es 4.17.21 与 more-itertools 10.0.0 历史实跑 |
| Python | 授权解释器 + 桥脚本 + 锁定 wheel 重打包 | 缺声明、摘要不符、解析到外部的模块一律拒 | `py_bridge` 8 项、`py_foreign` 7 项历史记录；`zio-py` 16 项（本轮 1 项一次性忽略）、`package_mode` 8 项（本轮，含复合值字节/i64 回传） |
| C（构建期） | 构建期类型化包装（ADR-082） | 目标、ABI 与摘要须声明；不含运行时装载 | `cffi_contract` 14 项（本轮）；zlib 1.4 `crc32` → `3421780262` 历史实跑 |
| 句柄与值 | JS 句柄可回传且身份保持，复合返回值与集合内的句柄可原样回传；Python 值信封 `{"__zio_bytes__": base64}` 双向、i64 精确，复合值可回传 | 形状恰为 `#js<engine>:<slot>` 的字符串不能作为文本跨界；跨引擎或已释放句柄具名拒绝；Python 值树深度上限 64 | `zio-js` 102 项（本轮）、`zio-py` 16 项（本轮）；`handle_interop_contract` 与 `package_mode` 复合回传合同 |

### 5.2 入站（外部调 Zio）

| 路径 | 形态 | 边界 | 合同与证据 |
| --- | --- | --- | --- |
| Rust 嵌入 | `Session`/`ModuleSession`，按 `.zioc` 声明导出名调用 | 共享预算、授权与结构化错误；装载失败回退；拒绝同名重载、私有导出与跨调用续体 | `ffi_embed_contract`（M1 第二轮 204 项合跑） |
| C 嵌入 SDK | 版本化 ABI 0.1（`include/zio.h` + `libzio_embed.a`） | major/minor 与 `struct_size` 协商；线程亲和；默认零授权；每调用预算；回调重入拒绝；panic 捕获；截断 `struct_size` 拒绝 | `cargo test -p zio-c-embed`；打包树 `cc` demo 全项 PASS（add=42、字节/BigInt 往返、宿主回调、双会话隔离、跨线程 `ZIO_ERR_THREAD`、fuel 耗尽后恢复、`(host/exit 3)` 不终止宿主、重复 close） |

### 5.3 FFI 首版边界的显式排除

- 任意系统搜索路径、裸函数签名的运行期动态调用：不在首版。
- 原生包装包的**运行时装载**（在任意原生代码运行前校验目标、ABI 与实际字节）：仍为**提议**，见 §6。
- 不受信任的原生库：走具备 OS 隔离与取消证明的子进程 profile；`fuel`、deadline、深度与子进程终止分别验证。

参考实现口径（对照，不改变本仓库合同）：出站对照 [Python ctypes](https://docs.python.org/3/library/ctypes.html)；入站对照 [Python 嵌入与扩展](https://docs.python.org/3/extending/embedding.html) 与 [Node-API 的 ABI 稳定性](https://nodejs.org/api/n-api.html#implications-of-abi-stability)。受信任的进程内 C 代码具有宿主进程的 OS 权限，语言能力门约束安装与跨界调用；无法信任的库走具备相应 OS 隔离与取消证明的子进程 profile。`fuel`、deadline、深度与子进程终止分别验证，不互相替代。

首版按 [ADR-020](../design/adrs.org#adr-020) 与 [R-FFI](../design/spec/13-ffi-embed.org) 区分已有入口、架构决定与候选接口。下节保留旧编号下的首版承诺。

### 5.4 四后端与 ZBW2 的独立验收

[互操作 #109](https://github.com/use-zio/zio/issues/109) 与 [线协议 #110](https://github.com/use-zio/zio/issues/110) 按下表分开取证。当前列为源码范围，不能据此推断端到端通过。Book 的 `skip planned` 不计作实跑。paca 未同步。

| 边界 | 源码范围 | 另需验证 |
| --- | --- | --- |
| 声明与目标 | `toolchain/cli/src/{pkg,foreign_require}.rs` 按生态、名称、版本和摘要装配 JS 与纯 Python | 必需和可选授权、撤权、错目标与错签名。桌面四后端、浏览器与 WASI 组件适配、iOS 和 MCU 静态裁剪分开取证 |
| 进程会话 | `contribs/native/py/src/sidecar.rs` 使用 NDJSON。`langs/zbw/src/frame.rs` 提供单帧编解码 | 锁定 Python 环境下调用 pandas，比较本地值、远端句柄和 Arrow 批量映射。验分帧、背压、取消竞态、崩溃重启、迟到释放和残留租约 |
| 制品和原语 | `langs/zbw`、`langs/core/src/vm/wire_zbw2` 有 Rust 编解码路径。关键节编号不证明链接或授权 | [ADR-027](../design/adrs.org#adr-027) 原语正反例、[ADR-028](../design/adrs.org#adr-028) 清单与引用校验、独立字节向量、纯 Zio 写侧固定点、目标端 XIP 与峰值内存分别验收 |
| 反向导出 | 版本化 C 宿主 SDK 的证据见 §5.2 | 用外部 C 与组件消费者分别调用生成的 Zio 导出，核对签名、错误、所有权与释放 |

## 6. ADR-094 采纳承诺（不得静默取消）

[ADR-094](../design/adrs.org#adr-094) 于 2026-12-12 **部分采纳**。以下承诺属于首版范围，任何计划、文档或实现调整都不得无声取消；取消或推迟必须写明新的决定与理由。

| # | 承诺 | 首版状态 | 证据 | 缺口 |
| --- | --- | --- | --- | --- |
| A1 | 版本化 C 宿主嵌入：独立 major/minor、`struct_size` 协商、固定宽度标量与指针加长度、默认零授权、会话线程亲和、每调用预算 | 已落地 | `zio-c-embed` 合同 + 打包树 `cc` demo | **未入发行**（R3）：外部宿主无法下载 SDK 与头文件 |
| A2 | 会话与制品：按制品声明的模块与导出名装载/调用，返回结构化诊断；装载失败不提交模块；关闭释放根与宿主资源 | 已落地 | `ffi_embed_contract`、C demo | 无 |
| A3 | 值与所有权：nil/布尔/精确整数/浮点/UTF-8/字节/不透明值；大整数显式无损；释放后与跨会话使用可检查；线程归属拒绝发生在访问堆之前 | 已落地 | C demo（字节/BigInt 往返、跨线程 `ZIO_ERR_THREAD`） | 无 |
| A4 | 兼容验证：既有 ABI 由**已发布头文件**与新运行库交叉验证 | 部分 | 同一 C 程序对当前与冻结头分别编译运行 | 首个已发布头文件尚未产生（依赖 R3） |
| A5 | 原生包装的构建期路径（ADR-082）保持可用 | 已落地 | `cffi_contract`、zlib 实跑 | 无 |
| A6 | 原生包装的**运行时装载**（校验目标、ABI、字节后才执行） | **提议；明确不纳入首版，未实现** | — | 需要平台装载器合同；不可保证的平台改走预链接注册。首版按 ADR-082 的构建期包装，**不得在计划或宣传中被写成已支持** |

A6 的落地需要一份新的 ADR 决定（平台装载器合同与隔离边界），不是实现细节；在该决定出现前，A6 保持提议状态。

## 7. 冲突与提案

### 7.1 已解决的冲突

| 编号 | 冲突 | 处置 |
| --- | --- | --- |
| C1 | 本文件旧版称「C 嵌入、原生包装装载与隔离边界登记为 ADR-094 **提议**，采纳前遵循现行 ADR-082」 | ADR-094 已于 2026-12-12 部分采纳：C 宿主嵌入半部分**已采纳**并落地（A1–A5），原生包装运行时装载半部分**仍为提议**（A6）。旧口径作废，以 §6 为准 |
| C2 | ADR-087 决定 7 要求特殊形式 59/63 → 18，而冻结期禁止新增语言特性 | 澄清：**收敛是迁移不是新增**——以宏等价替换时，行为合同必须同时证明两形一致；特殊形式数量本身不是首版退出条件，但每一步迁移都必须有合同 |
| C3 | 同步实现能否宣称符合异步调度合同 | 同步 CLI 可走同步根处理器。异步调度器下的阻塞文件调用不满足 ADR-091；未支持的操作须明确拒绝或限定在同步配置。P2 已由 ADR-117 裁决（见 C6）：首版不要求全部异步，未支持的操作走显式同步边界或拒绝 |
| C4 | 本文件 §1 的旧口径称「切换流程细则待定」 | ADR-096 就**它明确列举的语法方向**批准一次性切换，ADR-097 收编其中两条待决（§1.1）；其余切换流程（双 edition 共存、旧 edition 退役）仍待定（P1）。本次 ADR-096/097/098 迁移验收已完成（§1.1：完整发布档 12 gate PASS／0 FAIL／0 SKIP，末项 `test-self-host-raw` 亦通过），尚未对外发布、未提交 |
| C5 | 本文件 §1.1 旧口径称「多 arity 的表面与分派策略」「Set 与对象的读取记法」仍暂不定 | ADR-097 已收编并定案：多分支参数表（固定数优先、不依赖源序、拒绝形态与不匹配错误一处）与读法唯一化（`[]`／`{}`／`#()`／`#{Class :k v}`）。**模块交互与嵌套边界**由 ADR-098 与 R-MOD-14 细化 ADR-096 决定 7 / S7（§1.1）；语法切换已落盘并纳入本轮发布档，无新增 Edition 或冻结例外 |
| C6 | P2：首版是否要求全部文件操作异步化（ADR-091 目标态） | 已裁决（ADR-117，2026-12-15）：首版**不要求**全部文件操作异步。默认 Native 纤程根循环将 `FSOpen`（除 `:create-new`）、路径操作（`FSStat`/`FSExists`/`FSListDir`/`FSMkdir`/`FSRemove`）与流 `StreamRead`/`StreamWrite` 交给磁盘队列；显式同步边界为：非纤程调用、宿主自装根处理器、处理器转发中的待交付退出、无异步后端或仅支持 open 的局部后端、退出钩子/取消 unwind 清理、`flush`/`seek`/`close`、`:create-new` 临时文件获取，以及 `rename` 提交点（始终同步）。已开始系统调用不可抢占，迟到结果丢弃、已完成写入不可撤回；这些是合同而非静默退化 |
| C7 | P4：WASI 制品的产出路径（预构建 runtime 随发行分发，还是构建期预编译） | 已裁决（ADR-118，2026-12-15）：核心发行树携带预构建 `share/zio/wasi/zio-wasi-template.wasm`；`zio build --target wasm-wasi` 将 payload 注入模板（24 字节 slot：offset/len/FNV-1a；payload 放在 `__heap_end` 之上的独立页，运行时校验区域与校验和），输出单个自包含 `.wasm`。安装树不调用 cargo、不依赖 checkout；仅在开发 checkout 缺模板时回退 cargo。打包构建期需要 `wasm32-wasip1` target |

### 7.2 待决提案（需 ADR，尚未决定）

| 编号 | 提案 | 理由 | 需要谁决定 |
| --- | --- | --- | --- |
| P1 | edition 切换流程细则：双 edition 共存、旧 edition 退役条件、破坏性变更的判定清单 | ADR-096/097 只覆盖其列举的语法方向；正式 Edition 通道的细则仍未定义 | 设计侧（`docs/design/adrs.org`） |
| P3 | 原生包装运行时装载的平台装载器合同（A6） | **首版明确不纳入**（§6 A6 维持提议）；后续需要逐平台的「校验先于执行」保证与回退（预链接注册） | 设计侧（ADR-094 补充） |
| P5 | 标准库根与 Edition 兼容、包根映射、共享锁来源及旧清单退役 | `net` 等新根可能改写旧导入。迁移不能隐式换包或破坏冻结安装 | [ADR-101](../design/adrs.org#adr-101)、[ADR-102](../design/adrs.org#adr-102) |
| P6 | 资源与流的类型关系、可替换入口、初始化 Fixture、外语绑定时机 | 进程继承流、裸文件调用、外语模块初始化都可能使目标合同失效 | [ADR-100](../design/adrs.org#adr-100)、[ADR-103](../design/adrs.org#adr-103) 至 [ADR-107](../design/adrs.org#adr-107) |
| P7 | 常驻换代、镜像复用、数据库扩展、实例与远程任务 | 先明确外部提交、恢复授权与旧版本兼容，再决定交付边界 | [ADR-108](../design/adrs.org#adr-108) 至 [ADR-112](../design/adrs.org#adr-112) |
| P8 | 内省描述、World 身份、跨入口授权与 Zioge App 启动方式 | 先验只读查询不执行用户代码且不跨修订，再开放开发会话。镜像检查、应用运行和发布服务分别验收 | [ADR-113](../design/adrs.org#adr-113) 至 [ADR-116](../design/adrs.org#adr-116)、[路线图 §12](roadmap.md#12-动态语言环境与-zioge-app) |

## 8. 已知风险登记

与 [roadmap.md §6](roadmap.md#6-已知风险登记首发阻断项优先) 同步，细节在此展开。**R1、R2、R3 与必达链直接相关**（锁负例、app 锁图、可下载 SDK）；R5、R6 决定基础文件 IO 的成立表述；R4 只在宣称 WASI 时生效；R7 决定必达工程的验收证据等级；R8 约束自举归属的替换与删除动作（§11）。

| 编号 | 风险 | 定位 | 首发要求 | 归属 |
| --- | --- | --- | --- | --- |
| **R1** | 源码导入与锁定闭包的一致性 | `collect_dependencies` 从每个导入方解析图边，按包、主版本、摘要和模块路径区分身份。`package_manager_contract` 覆盖多主版本、传递边、替换和错误模块头 | 在候选构建中复验缺失、歧义或冲突均具名拒绝，不留制品 | CLI 打包 |
| **R2** | 应用启动时的项目根与授权 | `run_app` 给源码应用装配锁图和外语加载器，保留启动器授权。`.zioge` 不借项目锁恢复权限 | 同一项目验缺锁、缺依赖、篡改摘要三类拒绝，另验无源码、无原缓存的异机正例 | CLI 应用面 |
| **R3** | C SDK 可下载性与 ABI 基线 | `.github/workflows/release.yml` 为核心版本配置独立目标归档、校验和与探针 | 核对下载制品及外部宿主调用，冻结首个已发布头文件（A4）。本地构建不构成发行证据 | 发行 |
| **R4** | **WASI 制品产出依赖 checkout**（构建路径已解决；WASI 仍按项未宣称） | `write_wasi_app` 从安装树 `share/zio/wasi/zio-wasi-template.wasm` 注入 payload（`__heap_end` 之上独立页 + 24 字节 slot/checksum）；`langs/cli/tests/bundle_contract.rs` 20 项通过（含无 checkout/cargo 的安装树构建与 `wasi_payload_survives_heap_allocations`）；`tools/package.sh core` 装配模板；`cargo build -p zio-wasi --target wasm32-wasip1` 成功，Node `node:wasi` 实跑 `examples/toolchain/app.zio` 输出 `49`/`50`；本机无 wasmtime，Wasmtime 权限合同未复跑 | 宣称 WASI 前须在目标平台从发行归档复跑构建/运行与 preopen+grant；产物产出不再阻断 | CLI 打包 + 发行 |
| **R5** | 泛型方法在挂起后完整返回 | 编译方法通过 `vm_method` 进入同一调用链，方法组合在 `hof.zio` 表达 | 验证直接调用、`call`、`apply`、外层处理器恢复、类修订与同 VM 进展 | VM 调度 |
| **R6** | 文件操作的调度与取消 | Native 磁盘队列接收路径操作和文件流读写，同步边界见 §4 | 检查撤销、迟到结果、提交次序和权限拒绝 | 宿主 IO |
| **R7** | 验收制品与发行身份 | `acceptance_projects` 从 release 装配归档验收。工作流另将 `count` 与 `expected` 交给独立 runner | 记录候选提交、目标、摘要和两个 runner 的结果。单机隔离环境不计异机 | 验收 |
| **R8** | 把推迟首版宣传误当作删除许可，可能移除对外承诺或引导依赖 | [ADR-099](../design/adrs.org#adr-099) 与 §11 退役候选 | 先证等价替换，或排除引导、内外消费者与对外承诺；同批迁移全部引用及合同 | 自举归属 |

## 9. 验收与基准

门禁档位：`just check`（快速，< 2 min）、`just test`（= `just verify ci`）、`just verify wasm`、`just verify release`、`just verify selfhost`（三阶段固定点，release 档，> 1 h）。单次运行产出 `target/reports/latest.{md,json}`。

性能口径一律引用 [基准方案](benchmarks.md)：冷启动、三阶段编译、续体捕获、长会话、流式 I/O 分层测量；结果先校验再计时；冷热不混；缺工具显式 skipped；失败不留工件。没有可信基线前不承诺倍率。

验收记录须含：日期、修订与环境、命令、退出码、结果摘要与未测范围。debug 与 release 装配的差异必须写明（R7）。

### 9.1 M1 开发树验收（2026-12-15）

`77d6360` 加未提交改动，`x86_64-unknown-linux-gnu`，Rust 1.100.0。版本保持 `0.0.1`。以下区分开发期间定向结果、集成门与候选发行证据。

- 包身份定向合同 `cargo test --package zio-lang --test module_identity_contract` 退出 0，18 项通过。测试从本地源打包安装，脚本与应用覆盖传递边、双主版本、异目录启动、缺锁、缺包、伪摘要、缓存污染、悬边、未声明及错误主版本。该次结果早于后续 VM 和外语入口集成。
- 集成后定向合同（开发测试档）：`cargo test --locked -p zio-core --test contracts -- zos_contract:: macro_param_table_contract:: update_class_contract:: layer_contract:: cffi_contract::` 退出 0，118 项通过（含泛型方法挂起后返回、`call-next-method` 顺序与类修订隔离、宏参数表三面等价）；`-p zio-core --test contracts -- type_algebra_contract:: protocol_contract:: slot_type_contract:: declare_contract::` 退出 0，62 项通过（ADR-093 L1 类型代数、协议、槽类型与声明合同的 AST/meta/VM 三面验证）；`-p zio-host --test disk_queue_contract` 15 项通过；`-p zio-lang --test io_async_open_contract` 7 项通过（真实文件读、写、路径操作的调度进展）；`-p zio-lang --test io_stream_contract` 的短读写/零进度/越界进度/部分失败结构错误 1 项与 `with_open` 5 项通过；`-p zio-lang --test package_manager_contract` 的 `--app --grant js` 1 项与 Python staging 清理 1 项通过；`-p zio-core --test async_fs_open_contract keeps_the_synchronous` 4 项通过（非纤程 `FSOpen` 回退同步根处理器；仅支持 open 的后端对路径操作保持同步面；处理器转发中的路径操作与 `FSOpen` 都走同步回退）；`host_without_async_fs_keeps_the_synchronous_face` 1 项通过（无异步后端宿主下 `FSOpen` 与路径操作直接走同步面）；`handler_forwarded_stream_operations_keep_the_synchronous_fallback` 1 项通过（处理器转发的 `StreamRead`/`StreamWrite` 走同步回退并完成真实读写）。
- 2026-12-15 外语值合同（子代理定向复跑，Linux x86_64，开发测试档）：`cargo test --locked -p zio-js` 102 项通过（`handle_interop_contract` 12/12，含复合返回句柄直接回传、集合内嵌套句柄、跨引擎/已释放拒绝；`collection_interop_contract` 19/19）；`RUST_MIN_STACK=134217728 cargo test --locked -p zio-py` 16 项通过、1 项忽略（`package_mode` 8 通过/1 忽略，含复合字节信封与 i64 回传）；`RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test package_manager_contract -- js_foreign py_foreign_require` 15 项通过（含离线复合返回句柄合同）；`cargo test --locked -p zio-core --test contracts -- cffi_contract::` 14 项通过。真实第三方 wheel 未复跑（`ZIO_PY_PACKAGE_FIXTURE`/`ZIO_PY_WHEEL_SITE` 未设置），不据此宣称。
- 2026-12-15 网络按项定向复跑（子代理，Linux x86_64，开发测试档；不作为首版声明）：`RUST_MIN_STACK=134217728 cargo test --locked -p zio-host --test tcp_contract --test tcp_dns_contract --test tls_contract --test http_io_contract` 通过 14+8+7+9=38 项；`-p zio-host --lib transport::tcp::` 1 项；`-p zio-lang --test io_tcp_contract --test io_tls_contract --test http_contract` 通过 4+3+10=17 项；`examples/acceptance/service/main.zio` 以 app 模式与授权端点实跑退出 0（`echo-status: 201`、慢客户端隔离、TLS 200、挂起读取消、close 一次与复用拒绝）。未发现 insecure 开关；实际缺口：无 Happy Eyeballs（`connect_named` 按候选串行拨号共享同一绝对期限）、`tcp-listen` 仅数字 IP、无并发 TLS 服务合同与 abandoned accept/connect 迟到结果直接合同、命名解析失败无合同；`libs/zio/http.zio` 头部过时 TLS 注释已修正。
- 2026-12-15 文件 IO 同步/异步边界（子代理定向复跑，Linux x86_64，开发测试档）：`RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test async_fs_open_contract` 20 项通过、0 失败、0 忽略；`RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test io_async_open_contract` 7 项通过。新增 7 项合同覆盖：`rename` 始终同步提交点、`:create-new` 同步获取临时文件、`flush`/`seek`/`close` 同步、路径操作经有界队列执行、`:atomic` 临时文件获取与提交同步、宿主自装根处理器走同步面、已开始写取消后字节保留且迟到结果丢弃。无生产源码改动；P2 裁决与全部同步边界记录在 §7.1 C6 与 ADR-117。
- 2026-12-15 特殊形式与间接 `perform`（子代理，Linux x86_64，开发测试档）：当前注册表按 ADR-096 切换后为 62 臂（`defn`/`lambda` 已退场，`reexport` 为模块头唯一子句）；新增 [`special-forms-migration.md`](special-forms-migration.md) 记录逐臂分类与 S0–S8 分步迁移/等价合同/删除条件，`syntax-audit.md` 校正计数；`docs/book/syntax-reference.org` 与 `docs/book/07-vm-artifacts-roadmap.org` 同步为 62 并补 `reexport`，`just test-org-syntax` 23 项通过。S0 镜像校准：`langs/core/src/builtins/query.rs::SPECIAL_FORMS` 与 `core_special_forms_contract.rs::DISPATCH_ARMS` 补 `reexport`，新增 `registry_dispatch_arms_match_mirror_and_help_table` 反向校验注册表↔列表↔帮助表；`RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test contracts -- core_special_forms_contract:: query_contract::` 36 项通过。`effect_contract.rs` 新增 `perform_inside_a_wind_after_hook_resumes_and_keeps_the_body_delivery`（正常退出与错误 unwind 两路径）与 `perform_inside_a_native_callback_face_is_the_typed_s1_boundary`；`... -- effect_contract:: core_special_forms_contract::` 103 项通过。未改语言语义；62→18 迁移实施尚未开始。
- 2026-12-15 WASI 产物产出（子代理，Linux x86_64）：ADR-118 预构建模板注入落地；`cargo build --locked --release -p zio-wasi --target wasm32-wasip1` 成功；`RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test bundle_contract` 20 项通过（含 `installed_wasi_build_needs_no_checkout_or_cargo` 与 `wasi_payload_survives_heap_allocations`；wasmtime 缺失的运行时项走文档化跳过路径，本机由 Node v26 `node:wasi` 实跑 `examples/toolchain/app.zio` 输出 `49`/`50`、大 payload 输出 `20000\n42`）；`tools/package.sh core --profile release` 装配出 `share/zio/wasi/zio-wasi-template.wasm` 并列入 manifest；`.github/workflows/ci.yml` rust job 安装 `wasm32-wasip1`。WASI 仍保持按项未宣称（无 wasmtime 权限复跑/异机发行归档）。
- `just check` 退出 0：fmt-check、version、lint、unit 4 pass，单测 286 通过、0 失败、0 跳过（开发档 `target/reports/latest.md`，50.2s）。
- 集成前外语探针在开发 CLI 上运行 `lodash-es 4.17.21` 和重新装包的 `more-itertools 10.0.0`，授权调用和移除 registry 后调用退出 0，缺授权、缺归档和摘要篡改均拒绝。构建期 C 桥与系统 zlib 对 `123456789` 得到相同 CRC32 `3421780262`。这些按项结果不覆盖 `--app` 与独立 C SDK。
- 本机离线发行装配：在 Debian 13 的 `rust:1-slim` 基础镜像预装 `libclang-dev` 后，用 `--network none`、只读 `/src` 构建 `0.0.1` 的 `x86_64-unknown-linux-gnu` core 与 c-embed 归档到 `/tmp/zio-m1-out`（`sha256sums.txt` 校验通过）。`target/m1-local/accept-cli-tool.sh` 退出 0：归档解包、断网冻结安装、`unshare` 验证、授权子进程、原子写失败保旧与取消前后语义 PASS，封存可执行文件在 `debian:trixie-slim --network none --read-only` 中输出逐字节一致。`target/m1-local/accept-c-embed.sh` 退出 0：仅从归档取头/库/示例的 C 宿主 probe 与容器 consumer PASS（ABI 0.1、不兼容拒绝、零授权文件读拒绝、会话隔离、异线程调用拒绝、关闭后拒绝）。这是本机容器隔离结果，不是从候选发布下载的制品，也不是异机验证。
- 完整发行档 `just verify release` 退出 0，30.2 分钟，11 pass / 0 fail / 1 skip（`contribs-tensor` 因本机缺 `torch` 跳过，未计为通过）；测试 2655 通过 / 0 失败 / 5 跳过，其中全量 workspace `contract` 2642 通过 / 5 跳过（含 `io_stream_contract` 23 项、`io_tcp_contract`、`acceptance_projects` 与所有 workspace 合同），另有 lsp、mcp、contribs-python、wasm、build-cli、release-consistency 通过。报告见 `target/reports/latest.md`。该档是开发树验证，不是候选发布实跑。
- 尚未完成：候选修订的发布工作流、从下载归档复链、独立机器运行与自举固定点本轮复跑；版本保持 `0.0.1`，未提交、未推送、未打标签。发行流程与 `.zioge` 跨 minor 兼容影响按[发行流程](release.md)单列。
- 2026-12-15 产物命名与目录整理（未提交）：浏览器 WASM 公开文件统一为 `apps/site/public/wasm/zio.js`、`zio.d.ts`、`zio.wasm`、`zio.wasm.d.ts`（保留内部 `./zio_bg.js` 导入命名空间；npm 包仍为 `@lszio/zio-core`，`main`/`types`/`files` 指向 `zio.*`；旧 `zio_core.*` 公开名直接移除、无别名）。站点 `Dockerfile`、两份 compose、`build-wasm.sh`、`build-site-zioge.sh`、`deploy-stack.sh`、`preview-stack.sh` 收拢到 `apps/site/`；ESP32 平台探测固件从 `apps/esp32/` 移到 `contribs/platforms/esp32/`（平台目标探测，非应用）。验证：Node 加载重命名 WASM 成功，站点/npm 身份合同 17+11 项通过，`node apps/site/scripts/check-build-info.mjs` 通过，`cargo test --locked -p zio-lang --test bundle_contract browser_bundle_runs_through_the_wasm_engine` 通过，`just test-wasm` 通过（含 wasm-bindgen 重建与身份/npm 合同），`cd apps/site && bun run build` 通过，`apps/site/scripts/build-site-zioge.sh --site-dist apps/site/dist-zio -o /tmp/zio-site-layout-test.zioge` 退出 0，`contribs/platforms/esp32/acceptance.sh` 退出 0，`docker compose ... config` 与壳脚本 `bash -n` 退出 0。历史记录中的旧路径/旧名不重写。

## 10. paca 同步状态

paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530` 当前会话无可用连接器（`o2ctl mcp list` 仅有 magpie 一个连接器），本目录**未同步**。不据其状态推断任何实现结论，也不以访问失败阻止仓库内工作。

## 11. 自举归属工作包（ADR-099）

[ADR-099](../design/adrs.org#adr-099) 已采纳三条测试与全面自举方向。[模块归属](../design/repository-structure.org)说明目标职责，§3.1 安排首发工作，本节列出实现替换与退役的前置。

**不参与 M1 首发判定**：Zio 化是实现选择，不改语义面、edition 与必达链。但触及必达链（包管理、bundle、镜像生命周期）的替换或删除须先有等价合同，不得在无合同的情况下删改（R8）。

| 工作包 | 状态 | 目标 | 验收 |
| --- | --- | --- | --- |
| S1 原语准入审计 | 部分 | `builtins::setup_env` 同时供应用户与编译器。GC、调度、资源和授权裁决保留在宿主，`hof.zio` 的遍历和 `libs/zio/io.zio` 的全写策略由 Zio 组合 | 其余逐项记录消费者和归属。合同证明等价，快路径另按[基准方案](benchmarks.md)证明收益 |
| S2 引导种子清单 | 部分 | §3.3 列出前端六个输入。Stage 0 先装入私有编译环境，`vm/loader.rs` 提供语法位置、排序、宏安装和导入等钩子。`install_compiled_compiler` 清除旧定义后核对 `zi-read`、`zi-expand`、`zi-apply`、`zio--compile` 均为编译函数 | 同时验三阶段固定点（`just test-self-host-raw`）与编译后程序行为。缺任何入口不得回退解释器 |
| S3 工具链 Zio 化 | 部分 | `package_manifest.rs` 在空模块根运行 Zio 校验器。`pkg check` 和 `pkg pack` 共用版本、edition 和同名目标的唯一性检查。求解、锁发射、bundle 与镜像编排仍在 Rust。下载、摘要验证、缓存发布与归档预算留宿主 | `package_manager_contract`、`image_lifecycle_contract`、`bundle_contract` 等价。空缓存可启动工具，项目同名代码不能替换工具，冻结锁字节一致 |
| S4 MCP 协议层 | 未做（阻塞于 harness seam） | 先在 `langs/core/src/harness.rs` 补 seam（`Session::compile` 诊断、`Budgets`、`CapabilitySet`、受限 runner 的进程与授权支持），再把 JSON-RPC 帧、工具表与 envelope 改为 Zio | `tools/mcp_live_test.mjs` 全部断言不削弱通过；未通过前 `zio-mcp` 仍是 Rust 引导产物（[工具自举缺口](tooling-selfhost.md)） |
| S5 格式化、文档查询与 JSON 编码 | 未做 | `fmt`、文档／元数据组织与渲染、JSON 编码策略改由 Zio 表达 | `fmt_contract` 幂等与往返；query 合同等价；`format-source` 的 Zio 消费者不变 |
| S6 退役审查 | 部分 | 正式 reader 已覆盖三组单测，移除独立测试解析器。其余候选见下表 | 满足 R8 再删除，未满足则保留并记录原因 |
| S7 站点渲染归并 | 未做 | `apps/site` 的 org 渲染与图／索引构建改由 `apps/server`（Zio）承担；浏览器交互层不动 | 站点构建与真实浏览器入口检查 |

S1、S2 先列依赖，S6 可并行审查。S3、S4、S5 各按直接前置推进，S7 属于应用工作。按 [roadmap.md §3](roadmap.md#3-阶段依赖与退出) 先满足阶段门，M3 验工具链自举，M4 另验无 Rust 的构建、运行与发行依赖闭包。

### 11.1 退役候选与首版取舍

| 候选 | 首版处置与删除前置 |
| --- | --- |
| `contribs/language-server` Rust 引导 LSP | `tools/build.sh lsp` 发行 Zio 入口。Rust 仍有 hover、completion、semanticTokens/full 和 `tests/protocol.rs` 的跨文件与遮蔽用例。`tools/lsp_probe.py` 尚未证明等价，保留 |
| `assets/interpreter/evaluator.zio` 与测试 reader | `evaluator.zio` 仍参与 Stage 0 与编译器自编译，保留。测试专用 `testing.rs` 已退役。2026-12-14 Linux x86_64，`77d6360` 工作树，逐输入比对发现旧读取器把 `#'str` 拆成 `#` 与引用，三项标准库夹具语法树不同。换用 `reader::read` 后保留全部行为断言，新增 `(apply #'+ [10 20])` 得 30。删除后 `cargo test --locked -p zio-core --lib -- eval::tests:: special::control::tests:: special::letloop::tests::` 退出 0，70 项通过。此项不证明生产编译器可脱离引导 |
| 数据库 provider 与镜像绑定 | [ADR-046](../design/adrs.org#adr-046) 的 SQLite、PostgreSQL 可信绑定继续保留。独立数据库包只扩展其上层。迁出 provider 先修订决定，再核对 `provider_contract`、`image_lifecycle_contract`、存量镜像与外部消费者 |
| `contribs/tensor` Python 后端 | 不增加首版门。分开评估 `libs/numa` 词汇、宿主机制与具体后端，先核对平台承诺、`test-tensor` 和调用方 |

网络服务和出站 FFI 继续按项声明，保留已有合同。文件、授权子进程、锁定构建、独立分发与 C SDK 仍属必达范围。

证据要求：每次替换或删除记录日期、修订、命令、退出码与未测范围；等价快路径须有基准；自举相关改动须复跑 `just test-self-host-raw`。

## 12. 2026-12-21 设计评审收口切片与线上 Issue 同步

> 关联已同步权威文档：[adrs.org](../design/adrs.org)（26 条 ADR）、[spec/](../design/spec/00-conventions.org)、[book/](../book/index.org)。本节为**待实施规划**（文档现行，尚未开始代码改动）。

### 12.1 本轮代码优化与架构收口切片（M1 收尾，发 `v0.1.0` 前完成）

| 批次 | 范围 | 依据与验收口径 |
| --- | --- | --- |
| **P0 · 编译修复与退场三面** | ① 修复 `zio-js` 28 处编译错误（适配 16B `Value` 瘦身）；② 退场三面矩阵、`conformance_three_face_contract`、`FACE_GAPS` 与 `evaluator.zio` 元解释器；③ Stage-0 Rust AST 仅留冷自举最小子集，所有行为合同与一致性套件收敛至 VM 唯一权威面 | [ADR-017](../design/adrs.org#adr-017)、[R-CONF-03](../design/spec/15-conformance.org)；`just check` + `conformance_contract` 全绿 |
| **P1 · 词法、往返与唯一语法收口** | ① 有限浮点保类型打印（`1.0`→`1.0`、`-0.0`→`-0.0`、`#c(3 0.0)`→`#c(3 0.0)`）与 `number->string` 对齐；② 字符串新增 `\0`/`\xNN`/`\u{...}` 并拒绝未知转义，`Value::String` Display 严格往返（含控制字符）；③ reader 拒绝 `1e400` 溢出浮点字面量与空名关键字 `:`；④ 修复 `Sexp::Float` `±0.0` Hash/Eq 不一致；⑤ `defmacro` 全面清退裸 `&` 与 `[]` 参数表（同步迁移 `core.zio` 与 `libs/`）；⑥ 将 `eql`/`equalp`/`eqv?` 迁出核心 prelude 进 `(shape cl)`/`(shape scheme)`；⑦ `handle` 真展开为 `with-handler` + `handler` 并删 `%handle` 臂 | [ADR-001](../design/adrs.org#adr-001)、[ADR-002](../design/adrs.org#adr-002)、[ADR-003](../design/adrs.org#adr-003)；新增往返与拒绝负例合同 |
| **P2 · ZOS、模块、诊断与工具链** | ① `defmethod` 畸形特化项报类型化错误；② 子类显式 `:arg` 覆盖父类别名（`SlotDefinition` 记录 `arg_given`）；③ `update-class` 修改超类时级联重算全部受影响子类 CPL 并失效分派缓存；④ `Layer` 注册表迁入会话独占（去进程级 static）；⑤ 脚本首次 `require` 前封死全局模块表回退（同步让 `zio test` 显式 `require`）；⑥ `typecheck :warn` 脚本默认 `:off`、`zio test`/`zio check`/REPL/MCP 对已标注单元默认 `:warn`，警告走 `stderr` / JSON `diagnostics` 数组绝不污染 `stdout`；⑦ CLI plain 路径独立支持 `--timeout-ms` 与 `--step-limit`；⑧ 修 `zio test` 主线程/worker 栈大小、每用例隔离、实测 `duration_ms`、透传真实 `ZIO-E*` 诊断码与位置、捕获用例 `stdout`；⑨ 消除 parse error 重复位置尾缀；⑩ **闭环 Issue #74**（`.zioge` `:features`/`:target` 兼容检查 + `zio image save` provenance 旗标） | [ADR-009](../design/adrs.org#adr-009)、[ADR-011](../design/adrs.org#adr-011)、[ADR-012](../design/adrs.org#adr-012)、[ADR-013](../design/adrs.org#adr-013)、[ADR-016](../design/adrs.org#adr-016)、[ADR-022](../design/adrs.org#adr-022) |
| **P3 · 随仓 Skill 基线（Issue #93 阶段一）** | 随 26-ADR 与 `ZIO-E*` 码表定版，新增 `.agents/skills/zio/SKILL.md` 及 `references/{errors,patterns,boundaries,large-project}.md`，与当前规范/源码零漂移（清除旧编号与退役 `letfn` 引用） | Issue #93 第一阶段；按真实报错字符串与新 ADR 编号逐条核对 |

### 12.2 线上 Open Issues 同步台账（2026-12-21 盘点，共 6 条）

| Issue | 标题摘要 | 归属里程碑 | 同步动作与边界 |
| --- | --- | --- | --- |
| **#74** | `.zioge` `:features`/`:target` 只解析不检查，`save` 无 provenance 旗标 | **M1（本轮 P2 必达）** | 安全/兼容门漏洞（[ADR-022](../design/adrs.org#adr-022)）；纳入本轮 P2 闭环并补合同 |
| **#71** | HTTP 传输整缓冲物化后才分发，缺增量 body 流式迭代宿主能力 | **M1（按项声明门 / 并发 HTTP 面）** | 从 `v0.1-convergence-and-release.md`“已完成的 Cut 43”中显式剥离单列，未闭环前不宣称流式 HTTP 上传 |
| **#93** | 随仓 Agent Skill 体系 + `zio doc --sexpr` / `--diag-format=sexpr` / 局部编译 | **拆段：Skill 入 M1（P3）；工具链入 M2** | Phase 1（`.agents/skills/zio/`）随本轮收尾落地；`zio doc --sexpr`、`--diag-format=sexpr` 与局部编译并入 [m2-m4-plan.md](m2-m4-plan.md) M2 工具链切片 |
| **#75** | 发行记录体系（release record 与多制品目录层） | **M2（v1.0）** | 不阻断 v0.1.0 单发行必达链；归入 [m2-m4-plan.md](m2-m4-plan.md) M2 兼容回归与多发行目录切片 |
| **#94** | 窄口强契约、三态渐进边界（`:shallow`/`:deep`/`:optional`）、能力令牌与 Effect `:one-shot`（ADR-012 深化） | **M2（L2 检查）→ M3（JIT 守卫）** | 归入 [m2-m4-plan.md](m2-m4-plan.md) M2 ADR-012 Stage 2 与 M3 Stage 3；具体声明语法目前为**提议**，须先经 ADR 裁决再落代码，不破 v0.1.0 冻结 |
| **#97** | Level 2 轻量自动验证层：JIT Translation Validation、`Model` 规约与可选 SMT 反例引擎 | **M3（轨道 A）→ M3+/实验（轨道 B）** | 轨道 A（JIT/编译器等价翻译验证）直接服务 M3“优化开关 `drift == 0`”门禁；轨道 B（`:verify` + 区间分析/可选外部 SMT）为 `toolchain/` 独立实验工具，严禁污染 `zio-core` |

## 13. 效应恢复与多值返回（2026-12-22）

基于 `aaf5493` 的本地工作树，依据 [ADR-005](../design/adrs.org#adr-005) 和 [R-CTRL-09](../design/spec/07-control.org#r-ctrl-09) 核验 VM 行为。修复前新增的前三项 `multiple_values_contract::handler_values` 用例均失败。`(multiple-value-list (handle (perform :ask) (:ask () (resume 1 2))))` 原来得到 `(1)`，修复后得到 `(1 2)`。VM 在恢复分支和操作子句完成时转交该次返回值，编译器在单值消费处清除附加值。

- `just check` 四门通过，单测 313 通过，默认跳过编译器和标准库制品重建两项。
- `tools/build.sh core --profile debug -o <临时目录>/zio` 新编 CLI，逐块核对手册 §3.2.1–3.2.2 的 3 个 stdout 和 2 个 stderr 示例。另测 19 个组合用例，覆盖逃逸、浅处理、条件分支、零值与映射字面量，全部符合预期。
- `just test-org-syntax` 23 项通过，含 Org 语料示例合同。
- 下列定向合同 202 通过，0 失败，含 5 项新增的处理器多值回归。未跑全量、发行或自举验证。当前环境没有可用的 paca 接口，本轮未同步。

```sh
RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test contracts -- multiple_values_contract effect_contract resume_delivery_contract with_handler_dynscope_contract extent_contract condition_restart_contract let_loop_tail_contract map_literal compiler_contract handler_contract mv_seal
```

## 14. 模块扩展与泛型方法冲突（2026-12-22）

本地工作树基于 `aaf5493`，对应 [ADR-011](../design/adrs.org#adr-011)、[ADR-013](../design/adrs.org#adr-013)、[R-ZOS-03](../design/spec/09-objects-zos.org) 与 [R-MOD-14](../design/spec/10-modules.org)。修复前，两项新增冲突用例均因重复登记成功而失败。现在 `defmethod` 在写入前检查同一表中的限定符和完整特化序列。模块体或导出校验失败会撤销本次加载登记的方法，已成功加载的依赖和外部副作用保留。

- [模块合同](../../langs/core/tests/module_v1_contract.rs) 新增 4 项，覆盖登记时拒绝、依赖方法与旧函数引用、失败后重试、限定符和 Layer 隔离、导出校验失败后的缓存失效、畸形特化拒绝。`explain-dispatch` 逐项断言 `:module`。
- 修正 Shape 和命名空间测试临时目录为实际写入的 `std/src` 布局。空成员负例按 [R-NOTA-09](../design/spec/01-notation.org) 核对读取期诊断及原始输入。以下定向合同 340 通过，0 失败，1451 项未选。

```sh
RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test contracts -- module_ zos_ amop_ layer_ class_ image_ dispatch_ defmethod generic_function namespace_keyword_contract
```

- `just check` 四门通过，单测 313 通过，默认跳过两项制品重建。
- `RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test module_surface_contract --test bundle_contract` 模块 18 项、打包 20 项全部通过。
- `tools/build.sh core --profile debug -o <临时目录>/zos-zio` 后，用临时文件模块按正反两种顺序 `require`，均在首次调用前拒绝第二个重复方法。改为 `:in Preview` 后，层外、层内、退出层后依次返回 `[:first :second :first]`，层内方法来源依次为 `pkg/second`、`pkg/first` 和 `pkg/render`。
- `zio build main.zio --target native` 显式映射依赖后，在仅含可执行文件的目录中运行。正常包返回 `[:a "pkg/a"]`，冲突包构建成功，启动加载时退出码为 1，诊断包含 `pkg/a` 与 `pkg/b`。检查发生在登记时，构建期不提前执行模块。
- 未跑全量、自举或发行验证。当前环境没有可用的 paca 接口，本轮未同步。

## 15. 有界 CLI 的模块根与运行预算（2026-12-22）

本地工作树基于 `aaf5493`，对应 [ADR-009](../design/adrs.org#adr-009) 和 [R-PROF-02](../design/spec/14-profiles.org)。修复前，有界入口忽略 `--lib-dir`，`load` 可以执行工作目录中的文件，信封的 `steps` 固定为零。入口返回函数时，信封报告失败但进程退出码为 0。

`--entry` 和 `--emit-framed` 现在只向模块加载器提供显式目录，入口和依赖共享步数、递归深度与截止时间。输出在捕获时限制为 64 KiB，结果无法编码时保留输出和步数并以非零状态退出。墙钟检查无法抢占正在执行的原生调用。

- [CLI 模块合同](../../toolchain/cli/tests/module_surface_contract.rs) 新增 9 项。首批 5 项在修复前均失败。修复后下列 CLI 合同全部通过，模块 27 项、打包 20 项、脚本与测试运行器 6 项。符号链接越界用例仅在 Unix 上启用。
- `just check` 四门通过，单测 313 通过、2 跳过。
- `tools/build.sh core --profile debug -o <临时目录>/bounded-zio` 后，在临时目录实跑[手册 §7.3.2](../book/07-vm-artifacts-roadmap.org)。显式指定 `--lib-dir lib` 时返回 42，本次记录 131942 步。去掉该参数并保留指向同一目录的 `ZIO_PATH`，报 `module not found`，退出码 1。相邻自省示例输出 `[true true true]`。

```sh
RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test module_surface_contract --test bundle_contract --test test_runner_contract
RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test contracts -- module_ bounded_execution harness_contract observer_contract
```

核心合同与其他检查并跑时，144 通过、1 失败。`harness_contract::max_duration_retains_output_and_truncation_event` 在 100 毫秒限时内未捕获预期的 `keep`，单独复跑 3 次均通过。保留原限时和断言，在上述核心合同命令末尾追加 `--test-threads=4` 复跑，145 通过、0 失败、1646 项未选。

本轮未跑全量、自举或发行验证。当前环境没有可用的 paca 接口，本轮未同步。

## 16. 核心绑定节与参数表统一（2026-12-22）

本地工作树基于 `aaf5493`。按 [ADR-002](../design/adrs.org#adr-002) 第 2、3 项和 [R-EVAL-05/06/08](../design/spec/04-evaluation.org) 统一 Rust 求值器、元求值器和编译入口。`let`、`let*`、`loop` 的非空绑定节都写成 `((x 1) (y 2))`。迁移旧 `loop` 时可保留多表达式主体，只有最后一项可处在尾位置。`defgeneric`、`defmethod` 和 `restart-case` 子句使用圆括号参数表，重启子句只接受固定数量的普通形参。解构槽中的向量及 `std/io` 的 `with-open`、`with-file` 宏语法保持原样。

[绑定合同](../../langs/core/tests/bindings_semantics_contract.rs) 新增的 3 项在改动前均失败。迁移还发现 `&key` 默认值展开会生成旧式 `loop`，以及 `(defgeneric f (1))`、带 `&optional` 或 `&key` 的重启子句未被拒绝。修复后，三入口绑定合同 11 项通过。同步迁移编译器、Prelude、示例和测试，给 [R-EVAL-08](../../tests/conformance/04-evaluation/) 添加多表达式、绑定节形状、尾位和实参数量 4 个用例。

```sh
RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test contracts -- bindings_semantics_contract condition_restart_contract vm_condition_contract control_transfer_contract core_special_forms_contract try_catch_category_contract lisp2_pure_contract image_contract let_loop_tail_contract module_v1_contract zos_contract lambda_list destructur --test-threads=6 call_surface_contract multi_arity_contract protocol_contract amop_contract docstring_contract
RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test conformance_contract
RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test bundle_contract --test io_stream_contract
RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --lib rebuild_stdlib_artifacts -- --ignored --nocapture
```

- 核心定向合同 335 通过、1459 未选。一致性合同 4 通过，覆盖清单 110 例。`just check` 四门通过，单测 313 通过、2 跳过。`just test-org-syntax` 23 通过。
- `tools/build.sh core --profile debug -o <临时目录>/syntax-checked` 后实跑 `examples/toolchain/semantics.zio` 和 `examples/toolchain/image-session.zio`，均成功。多表达式 `loop` 依次打印 0 和 1，返回 1。非法泛型参数、向量参数表、两种重启标记及 `let`、`loop` 向量绑定节共 6 个反例均退出 1。
- 迁移后重建内嵌标准库，更新 `core.wire.json` 与 `core.zbw1.b64`。使用最终编译器再次执行 `rebuild_stdlib_artifacts`，`sha256sum -c` 确认 `core`、`hof` 的两种格式共 4 个文件与本轮首次重建结果一致。
- 打包合同 20 通过。I/O 流合同首轮 21 通过、2 失败。两段 `with-open` 脚本均报 `symbol not found: eq`。改用 `=` 比较关键字并保留原断言，定向复跑 `with_open_allows_memory_reentry` 和 `with_open_closes_once`，两项通过。未重跑其余 21 项。
- 新编 CLI 联测外层 `x = 10` 下的 `let`、`let*`，以及累加 0 至 2 的多表达式循环和接收 40、2 的重启子句。循环依次打印 0、1、2、3，最后输出 `[10 1 3 42]`。

本轮未跑全量回归、完整自举或发行验证。当前环境没有可用的 paca 接口，本轮未同步。


## 17. 卫生宏的定义模块与局部函数作用域（2026-12-23）

本地工作树基于 `aaf5493`。按 [R-MACR-08](../design/spec/06-macros.org) 修复 `defsyntax` 展开。模板引入的名字遵循 `let`、`let*`、`loop`、`flet` 和 `labels` 的词法范围。模板中的值和函数分别解析，`quote` 中的名字保留为数据。编译器为同名局部函数和值分配独立的槽，嵌套闭包能同时捕获两者并写回原值。

[定义点合同](../../langs/core/tests/macro_defsite_contract.rs) 首批 4 项在修改前均失败。继续补测发现调用方可以补回模块排除或未声明的裸名。现在只在展开选中的子句时检查，保留无模块头脚本对非自有名字的调用点查找。另在 [Lisp-2 合同](../../langs/core/tests/lisp2_pure_contract.rs) 覆盖无宏时的同名槽和闭包写回。扩大回归后修复了宏生成 `defun` 时参数进入函数作用域的问题，并把两条局部语法测试的原始块迁移到 `#!<tag>…<!tag>#`。

```sh
RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test contracts -- macro_ syntax_object_hygiene_contract local_syntax_contract prelude_scope_contract module_v1_contract bindings_semantics_contract lisp2_ namespace_ shape_cl_contract flet labels closure capture resume handler_contract multiple_values_contract control_transfer_contract declaration_contract call_surface_contract multi_arity_contract --test-threads=6
RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --lib rebuild_stdlib_artifacts -- --ignored --nocapture
tools/build.sh core --profile debug -o "$tmp/hyg-zio"
```

- 核心定向合同 448 通过，1356 未选。测试中的 `meta` 入口委托 VM 执行，不作为独立求值引擎的验证。
- 用新编 CLI 加载临时模块。调用方把 `+` 定义为返回 999 的函数，模块宏的 `(+ 40 2)` 仍返回 42。普通 `defmacro` 按调用方取到 7。模块宏引用未声明的 `unknown-value` 时，原先会借用调用方的 91，修复后在调用位置报告 `symbol not found: unknown-value` 并退出 1。
- 同名值、函数和绑定到 `nil` 的名字返回 `[40 2 nil]`。闭包写回后返回 `[40 2]`。宏生成的 `&optional` 和 `&rest` 参数表返回 `[[1 5 nil] [1 2 (3)]]`。
- 在补充未声明裸名检查前重建 `core` 与 `hof`，`sha256sum -c` 核对两种格式共 4 个文件均与本轮重建前一致。
- `just check` 最终四门通过，单测 313 通过、2 跳过。

本轮未跑全量回归、完整自举或发行验证。当前环境没有可用的 paca 接口，本轮未同步。

## 18. 绑定语义交叉验证（2026-12-23）

[绑定合同](../../langs/core/tests/bindings_semantics_contract.rs) 增加 5 个独立环境下的 AST 与字节码对照场景。定向执行 `bindings_semantics_contract` 共 12 项通过。用 `tools/project-status.sh` 刷新统计后，`just status-check` 通过。本轮环境无 paca 接口，未同步。

## 历史范围（已归档，保留证据）




以下各节是**旧范围的实跑记录**，按当时的措辞与计数原样保留，不再回改，也不作为当前计划。里面的「下一步」「已知前置」等措辞属于当时；当前的退出条件、工作包状态与风险以本文件 §2、§3、§8 为准。原文在 git 历史（`5f84d33` 及之前）与项目 Notes 冷备份中。

**口径变化说明**：2026-12-13 之前，本文件同时承担「活计划」与「证据台账」两个角色，M0/M1 工作包表与阶段门禁按当时措辞书写。计划部分已按本文件 §1–§9 重写；历史实跑记录（日期、命令、计数、退出码、未测范围）全部保留在下方，未做删改；仅在必要时补充「当时口径」标注。

### ADR 原始实施记录与被替代写法

以下按原编号保存当时的状态行、实测、旧决定和迁移说明。代码块内沿用原 Org 写法。日期、测试数字、待合并和待复验等表述仅指原记录时点。现行条款见[决策索引](../design/adrs.org#decision-map)。

<details>
<summary>展开历史原文</summary>

**ADR-043**

```text
*状态：已采纳；perform/handle 核心语义与 VM Fiber 已交付（S1~S3 关账），Scope/取消合同专项待立项。*

*约束*​：合同先行——effect_contract 红先于实现；五门照旧；wire 三层；​~RUST_MIN_STACK=134217728~​；三面落地照旧（Rust special forms＋compiler.zio/evaluator.zio 资产臂——S1 钉同步语义三面同构，S2 只换分派后端不改表单形状）；验收门含续体安全边界重审清单（run_token×fiber、帧序回归、栈序 callee×handle clause、amb O-4 在 effect 下的走向）。实施切片与台账见历史台账（原 ../plan/history/0.4-campaign.md，git 历史 =5f84d33=）（T2＝S1~S3）。

*实施增补注（S1~S3 关账，2026-11-13）*​：S1（585d976）＝VM-only（ADR-021 stage-0 先例）：EffectHandler/Perform/EndEffectHandler/DeliverPending 四指令进字节码与 wire（49→53，三件套照旧）；deliver 双位点——子句 Return 交付在 [:perform] 后，slice 完成交付经 =zio--body-end=​ 标记在 body-closure 收尾位；pending 按 LIFO 弹交（pending_exit 存 DynFrame.exit 供嵌套 perform 复用）；slice 帧捕获 skip(holder) 取绝对深度坐标；resume＝delimited slice 普通可调用（funcall 即续行），multi-shot 照 WP-06。S2（5a5740a）＝ParkEffect 冻结通道（复用 ADR-032 pause 形状：unwind 不跑 cleanup、不派发 condition、extent 不弃置）；Scheduler 状态住 thread-local 注册表（整数句柄），CURRENT 发布经 thread-local 而非穿帧；协作式 run_quiescent（ready 队列＋定时器线性选取——S2 毫秒 sleep 无需堆）；resumed 快照 dyn_base=0（整链归快照所有，修复 EndDynamicWind 在恢复 extent 内误判）。S3（a209af5）＝scope 树住 SchedulerState（id→parent）；取消标记子树＋收割 parked/timer/ready fiber；scope_exit 脱离子树；Fiber.scope 经 CURRENT_SCOPE 在 park 时戳记；enter/exit 与 dynamic-wind 语义对接（取消点在 extent 内 after 必跑）。​*已知边界（如实声明）*​：perform 在 wind before/after thunk 或原生 HOF 回调内无法到达 handle 出口（嵌套 run_loop 捕获边界）——类型化拒绝；活动子句内 pause 丢弃 pending_resumes。二者挂历史审计整改记录（原 ../plan/history/audit-remediation.md，git 历史 =5f84d33=）随 0.4+ 检讨。
```

**ADR-044**

```text
*状态：已采纳；B2–B5 与 L1 交付（实施增补注与收口注在案）。*

*背景*​：表面现状实证（2026-11-11 探针，0.3 引擎）：​=(let [f 42] (f 1))=​ 报 "not a function: integer 42"——词法变量遮蔽头位调用，单命名空间（Clojure/Scheme 式 Lisp-1）；​=(map f [1 2 3])=​ 裸符号值传递调用成功；​=#'f=​ 打印为 =f=​ 且 =(map #'f …)=​ 报错——=#'=​ 仅为 =(quote f)=​ 糖且无有效消费者；docs 零处声明 Lisp-2。另有两套参数语法并存：fn/defn 向量参数（L1 多 arity＋解构）与 ZOS =defgeneric=​/​=defmethod=​ 括号参数。面积（B0 审计实测，plan/history/2026-11-11-surface-audit-b0.md）：bootstrap 资产 313 处 =(defn=​（evaluator 100／compiler 82／core 65／reader 28／expand 23／analyze 14）、libs 94 处、langs/core/tests 23 文件 175 处、语料 19 文件；​=#'=​ 全仓实际消费仅 syntax.org 1 处示例。用户目标函数「核心强大、可扩展」，2026-11-11 确认：T1（本 ADR）先于 T2（ADR-043 effects），defun 双形态融合，defn 永久别名，0.3（defn 面）照旧发布。排序理由：handle clause 形状在最终表面上只定义一次；两条线同动 eval/engine/调用解析，分波避免纠缠；语言身份是地基。

*决定*​：

1. *双命名空间*​：绑定环境分变量槽与函数槽。​=defun=​／​=defgeneric=​／​=defmethod=​ 写函数槽；​=defmacro=​ 亦写函数槽（宏＝函数槽条目带 macro 标记，头位命中即展开——B0 实证现状宏为 env 值绑定且编译面宏优先于用户 defn，分域后该行为自然成立）；​=defn=​／​=fn=​／​=def=​／​=defvar=​／​=let=​ 等写变量槽（值绑定）。
2. *头位解析序*​（头位为符号时）：词法函数绑定（flet/labels；macrolet 待办）→ 全局函数槽 → 值命名空间回退 → 类型化错误。​*B2 实施增补注*​：全部解析 miss（头位/​=(function x)=​/限定名）的消息统一保持 WP-07 既有口径 =symbol not found: f=——modules.rs 与 toolchain 系合同钉死该文本，Lisp-2 语义承载在解析序而非措辞；值位置读取 defun 名的专属提示（​=unbound variable: f (f names a function; use #'f)=​）保留。另两条实施增补：宏双写两槽（函数槽＋值槽，旧宏通道零改动）；VM 局部绑定存于帧槽而非 Env 链，故头位采用编译期判别——局部绑定名经 =lookup-fn=​ 端口查全局函数槽，有全局 defun 则 global-fn（Lisp-2 阴影），无则局部槽（Lisp-1 局部调用零破坏）。头位为 =(lambda …)=​ 形式或其他表达式 → 按值求值调用（较 CL 宽，显式声明）。值回退保住 Lisp-1 别名面：现有代码零破坏；阴影规则双面并存是设计——*defun 名*​：词法变量绑定不遮蔽，​=(let [f 42] (f 1))=​ 调用函数（Lisp-2 性质，与探针 1 现状相反）；​*defn 名*​：保持今日 Lisp-1 行为（let 遮蔽生效）。
3. *=#'x=​ → =(function x)=*​：取函数槽，解析序同头位（词法函数绑定优先）；​=#'(lambda …)=​ 即 lambda 值；旧 quote 糖语义作废（现无有效消费者）。新增 =funcall=​；​=apply=​ 适配函数对象。值通道不变：defun 只写函数槽，​=(map f …)=​ 对 defun 名报 =unbound variable: f=​（错误消息附 =#'f=​ 提示）；defn 名裸符号值传递照旧。
4. *defun 双参数形态*​（名字后首个元素为括号列表或向量，语法不相交、解析零歧义）：
| 形态 | 写法 | 血统 | 内部归宿 |
|---+---+---+---|
| 括号（CL） | =(defun f (x y &optional (z 1) &rest r) …)= | Common Lisp | 新绑定机制：​=&optional=​（含 initform）／​=&rest=​／​=&key= |
| 向量（case-lambda） | =(defun f ([x] …) ([x y] …))= | Scheme R7RS / Clojure | 复用 L1 三面同构解糖（确定性 % 前缀名），多 arity 机制零废弃 |
   每个 defun 二选一，判别沿用 =fn=​ 既有规则（B0 实证 =(fn (x y) …)=​ 列表参数与 =(fn ((x) …) ((x y) …))=​ 列表子句均已可用，compiler.zio =zc-multi-clause?=​）：名字后首元素为​*向量*​ → case-lambda 向量子句；为​*列表且首元素为顺序集合*​ → case-lambda 列表子句（复用 L1 解糖）；为​*列表且首元素为符号*​ → 单一 CL lambda-list（​=&optional=​／​=&rest=​／​=&key=​ 新机制）。三态语法不相交、解析零歧义；关键词不交叉（括号 lambda-list 内 =&rest=​，向量/子句内 =&=​，误用类型化拒绝附映射表）；解构（​={:keys}=​／​=[a b & r :as all]=​）仅属于向量/子句形态；docstring 头位不收（​=;; doc:=​ 保持单一文档来源，CL docstring 位置留待办）。
5. *错误分型*​：括号形态 =too-many-args=​／​=missing-required-arg=​；向量形态 =no-matching-arity=​；​=&key=​ 未声明键 =invalid-keyword-arg=​。四类消息三面（Rust 特殊形式／evaluator.zio／compiler.zio）同串。

7. *别名政策（永久）*​：defn/defvar 等为 core 内置永久别名，文档声明「defun 是主面，defn 是 Clojure 风格别名」。flet/labels 为函数命名空间词法绑定（labels 自递归修复——现 letfn 顺序绑定语义的无自递归边界随函数槽一并解决）；let/letfn/when-let 等保持现有形状为值绑定。B4 中 defvar（已绑定不重置）／defparameter（重置）／defconstant（名须符号）以 CL 语义进核心，cl.zio 的 documented divergences 随吸收消除；​*cl.zio 现役 defun 宏（类型化拒绝括号参数）必须在核心 defun 落地同片退役*——编译面同名宏会遮蔽核心特殊形式（B0 p6 实证机制），不删则主面失效。

*理由*​：探针实证当前是 Lisp-1，与「以 CL 为主要参照」的定位矛盾且 docs 零记录——本 ADR 补上身份缺口。case-lambda 是 R7RS 标准：吸收 CL lambda-list ∪ Scheme case-lambda 正是「吸收方言优秀设计、统一语义多种表达」纲领的操作化。值回退解析序使迁移成本最小化：bootstrap ≈267 处 defn、站点 35 文件语料、loom/groiz 全部零改动继续有效，行为翻转只发生在 defun 名上。ZOS 已是括号参数，defun 主面统一表面；arity（糖）／类型（真 CLOS）分派边界清晰。T1 先于 T2 保证 ADR-043 的 handle clause 只定义一次。

*代价（B2 实测增补）*​：锚点实测——=vm_execute_precompiled/sum_loop_unit=​ 交错三轮 +4.1~5.7%（中位 ~+5%），​=recursion_unit=​ +3.0%；二分实证（头位临时回退旧 =[:global]=​ 编译后回归不变）表明成本弥散于 Env 结构与 GC trace，而非头位解析机制。已落地的缓解：fn-epoch 快门（无 set_fn 时 fns 遍历整体跳过）、fns 惰性 Box（Env 增量 8B）、​=is_empty=​ 免哈希守卫。后续 PF-B2-1（原语级归因与回收）挂历史审计整改记录（原 ../plan/history/audit-remediation.md，git 历史 =5f84d33=）。原 ±2% 锚点门对 B2 按 P-4 先例以实测证据修订为「记录真实数字 + 优化项挂账」。

*其余代价*​：教学面两套参数语法并存，docs 须给三行决策规则（要解构→向量形态；要默认值／关键词→括号形态；要按类型分派→defmethod）。头位解析多一级函数槽查找：ADR-039 编译期槽缓存适配，运行时回退序实测锚点（±2% 门兜底）。​=#'=​ 语义翻转：现无有效消费者，语料 grep 兜底，迁移成本≈0。​=(let [f 42] (f 1))=​ 对 defun 名的行为翻转是 breaking：0.4 语义级大版本声明＋迁移指南。合同矩阵面扩大（defun/defn 双面 × 参数形态 × 控制交互）。

*B5 实施增补注（自举翻面，2026-11-13）*​：bootstrap 资产 313 处 defn→defun 翻面 + self-build 字节相等。翻面连锁暴露​*四类值槽消费者*​（全部改为 get_fn 头序＝函数槽先、值槽回退）：①Rust 侧 bundle 查找（loader×7、is_compiler_bundle_function、implementation checklist/call、frontend.rs 安装校验 =compiler artifact did not install a compiled zi-read=——defun 落 DefineFn 进函数槽，get_owned 必 miss）；②模块面（module.rs validate_exports/exported——module defun 成员导出报 "not an owned binding"，CLI 实证；env.rs import conflict 台账只查值槽——本地 defun 名不触发冲突）；③测试面裸名值位（stdlib_surface 的 =(fn? name)=​ 探针与 HOF 裸实参 =#'=​ 迁移）；④​*库内自引用*​（core.zio 四处 HOF 实参位裸名：​=(apply update-in …)=​／​=(apply and …)=​／​=(apply or …)=​／​=(reduce vector-conj …)=——B5 清扫只翻定义面，实参位漏网）。两面语义裁决：解析严格性两面​*一致*​（参数位裸 defun 名＝类型化拒绝）；​=and=​/​=or=​ 双身份——头位是 Rust 特殊形式（短路），​=#'and=​ 值调用走 core.zio defun（全参求值），头位调用永不进命名空间故断点被掩盖、仅 =(apply #'and …)=​ 值路径触发。方法论沉淀：翻面后必须按「函数名的全部值位消费者」清单审计（bundle 安装校验/模块导出/导入台账/HOF 实参），不能只翻定义面；模块合同缺 defun 导出钉板（defn 时代测试盲区）已补 2 测试。

*L1 实施增补注（CL 原生语义对账与收口，2026-11-18）*​：不加载 std.cl 的探针（CLI p1–p10 + 代码级对账）三分类结果——*已原生且正确*：defun 双形态、defvar/defparameter/defconstant、​=#'=​/(function x) 头序解析（词法函数槽链→根函数槽→值回退）、funcall/apply（函数对象可调、宏值类型化拒绝）、flet/labels AST 面（flet 捕获外层、labels 捕获子作用域，自/互递归实证可用）、letfn/when-let/if-let（stdlib 宏层）。*同名但行为不同*：std.cl 的 labels/flet 宏（letfn 展开，值槽顺序绑定、无递归承诺）与原生特殊形式三面遮蔽方向互斥——AST 面特殊形式赢（eval.rs 特殊派发先于宏检查）、编译面宏赢（zc-expand 先于特殊形式派发）、元求值面仅宏（evaluator.zio 无原生分支）；std.cl 在场时编译面 labels 自递归/互递归实证为 =symbol not found=​（CLI p2/p9），不加载 std.cl 则全部正确（p1/p10）——同名宏不是语义等价，是回归源。编译面 flet/labels 共享 reserve-all 语义（flet 也互递归，自注 documented divergence），与 AST 面 flet 隔离不一致。=#'(fn …)=​ 不认 =(lambda …)=​。*仅兼容层/未落地*：dolist/prog1/prog2/ignore-errors（维持兼容层，zio 以 loop/recur、do、try/catch 为原生等价，不进核心）；flet/labels 参数未接 CL lambda-list（=parameter must be a symbol=​，p3）；=missing-required-arg=​/​=invalid-keyword-arg=​ 零实现（欠实参报通用 wrong argument count p4；未声明键静默 nil p5——language-reference.org 已宣称 invalid-keyword-arg，文档先于实现）；too-many-args 元求值面缺口（B3.3 增补注）。

*L2 实施收口（2026-11-19）*​：上注「仅兼容层/未落地」段与对账缺陷段是对账时点快照；决定 1–7 随 L1 交付（27d9486）后不再描述现状——flet/labels 已接三态参数（与 defun 同一判别）、=missing-required-arg=​/​=invalid-keyword-arg=​ 已落地（patterns.rs 守卫扫键，三面同串）、元求值面 too-many-args 已发射、​=#'(fn …)=​ 认 =(lambda …)=​、std.cl 宏退役与 flet 隔离三面统一均已落库；dolist/prog1/prog2/ignore-errors 维持兼容层不变。

对账另暴露一个既存缺陷：lambda-list 的 too-many-args 守卫发射漏 quote——patterns.rs 与 compiler.zio 生成 =(error! too-many-args …)=​，=error!=​ 求值条件名 → 任何面都报 =symbol not found: too-many-args=​（p7）；dispatcher 的 no-matching-arity 臂正确携带 =(quote …)=​，同文件两臂不一致。lambda_list_contract 的断言 =contains("too-many-args")=​ 被错误消息文本假绿掩盖，VM 面行挂账（B3.4）同源于此。

*决定（选定语义）*：
1. *std.cl labels/flet 宏退役*：原生特殊形式三面接管；cl.zio 收缩为 dolist/prog1/prog2/ignore-errors + when-let/if-let 再导出，export 清单相应收缩。dolist/prog1/prog2/ignore-errors 不进核心。
2. *flet/labels 参数三态*：与 defun 同一判别（向量→fn 机制；子句列表→dispatcher 多 arity；括号→CL lambda-list 含 &optional/&rest/&key），AST/编译/元求值三面同一机制。
3. *flet 隔离三面统一*：编译面 flet 弃 reserve-all——闭包在外层状态先编译（编译期捕获清单不含 flet 槽位，机制与 AST 面同构），后 reserve+store；labels 保持 reserve-all（＝AST 面语义）。
4. *特殊形式不被宏遮蔽（三面一律特殊形式优先）*：编译面 zc-expand-once 对特殊形式名跳过宏展开（AST 面与元求值面已是特殊形式优先）；CL 语义特殊形式为保留字。
5. *参数诊断四类三面同串*：too-many-args（修 quote）、missing-required-arg（bind 欠实参，AST/VM 绑定入口抛出、元面经同一 bind 通道）、invalid-keyword-arg（未声明键，desugar 生成守卫扫键）、no-matching-arity（已有）。=error!=​/​=signal-condition!=​ 条件名一律 quote，发射点统一。
6. *lambda 为 fn 永久别名*（三态参数同 fn）：=#'(lambda …)=​、​=(function (lambda …))=​、头位 =((lambda (x) …) v)=​ 可用；文档声明「fn 是主面，lambda 是 CL 风格别名」。
7. *迁移顺序*：核心合同先行（cl_native_contract 新建，不加载 std.cl 三面矩阵）→ std.cl 宏退役同片 → lambda_list_contract VM 面解锁（B3.4 挂账闭合）→ 文档/站点语料更新 → Loom/Groiz 核对（零调用，指针随并）。

*约束*​：合同先行——=lisp2_contract=​ 矩阵先于实现（阴影规则 defun/defn 双面探针、​=#'=​ 双向、头位解析序全分支、undefined function vs unbound variable 分型、funcall/apply×函数对象、defun×call-cc、defun×dynamic-wind、defun×let）；defun 参数形态矩阵覆盖实参位／initializer 位／嵌套 defun（P1 教训：尾位置自测全绿是盲区）。五门照旧：release 构建／定向合同／全量 =--workspace --all-features=​ 0 失败／self-build 字节相等／锚点 ±2%。不进入本 ADR：CL package 系统、setf 泛化位置、reader 宏自定义、macrolet（待办）、存量 API 批量改名、defgeneric 向量形态。实施切片与台账见历史台账（原 ../plan/history/0.4-campaign.md，git 历史 =5f84d33=）（T1＝B0~B6）。
```

**ADR-049**

```text
*状态：已采纳（2026-11-17，P7-0 实施）。*
```

**ADR-050**

```text
*状态：已采纳；L1/L2 交付（AST／VM／meta 三面合同矩阵）。*
```

**ADR-051**

```text
*状态：已采纳；绑定面交付（AST／编译 VM／meta 三面 + let_lint 全仓强制门）。*
```

**ADR-052**

```text
*状态：已采纳；读取面交付（Rust reader／meta reader／fmt/testing 词法器同步）。*
```

**ADR-053**

```text
*状态：已采纳；实施中（0.7.0，破坏性 minor）。*

*实施实况（2026-11-22 交付）*：

1. *三面同步*：点对与塔字面量在三面全部贯通——AST 面（Rust 求值器）、meta 面（自举解释器 + 自举读取器 + 自举编译器）、编译 VM 面（compiler.zio 打 tag + wire 载荷扩展）。自举读取器新增点对状态机（dot 状态挂在**帧顶**——压栈会复制帧导致 close 弹不干净）、:dotted/:rational/:complex 三种节点；自举编译器新增点对常量打 tag、表单位置类型化拒绝、点对 quasiquote 模板在**节点层**处理（值层的规范化会把表尾展平，而模板的尾是 form）。
2. *支撑原生*：=list-parts= 与 =complex-parts=（探针式：非匹配返回 nil）——编译器打 tag 与 meta 面读取点对/复数部件用；=rational-text= 标量（canonical text，整数吸收：4/2 → 2）。
3. *nil=空表的迁移面*：空表统一为 nil 后，所有消费空表的序列原生必须容错 nil——=map/filter/reduce/get/slice/sort/apply= 全部改造（=apply= over nil 调零参）；空 rest 绑定是 nil（CL 语义）。
4. *跨型数值相等*：实现按本 ADR 决定 2 取**跨型**（CL 语义）——=(= 1 1.0)= 是 =true=，类别之别交给 =eqv?=／=eql=；这是相对 ADR-028 旧例（false）的**翻转**，已写入 CHANGELOG 与标准文档。
5. *有理数精确取整*：num-rational 的 Integer trait 向零截断，故 floor/ceil 自行实现（负有理数的 floor 在其下方）。
6. *合同*：cl_pair_contract 13 例、numeric_tower_contract 11 例（均 × 三面）、repl_history_contract 3 例（CLI 子进程）；bigint_contract 与 lambda_list_contract 按新语义改写。

*实施实况（2026-11-23 收尾）*：

7. *空表塌成 nil 之后的第二波*：值层把 =()= 收敛成 =Nil= 后，凡是「值 → 语法」回转的地方都要重新约定空表的形状，否则同一份源码在三面读出不同形状。=Value::Nil= 回转为 =Sexp::Nil=（nil 字面量）而非空表，于是 =(syntax-rules () ...)= 的字面量表在 VM 面读成 nil，宏展开拒绝「literals 必须是表」——宏层改收 nil 为空字面量表（Rust 与 meta 两侧同口径），=sexp_equal= 同口径认 nil ≡ 空表（模式匹配侧同一条规则）。wire 面的 list 参数同理：空参数表是 nil，不是类型错（与 captures 面的既有读法一致）。
8. *=(car nil)= 的类型化*：nil 即空表，空表没有首元素——CL 语义里这是 type error（不是「不是表」），故改类型化拒绝，旧 custom 文案退役；=(cdr nil)= 是 nil（CL 答案），而 =(stream-cdr nil)= 仍被拒（空流没有尾 thunk 可调）。
9. *dispatch 收窄两侧对齐*：=#C(= 只在跟括号时进 dispatch 集，未知 dispatch（=#car=）保持**一个** token，错误名带全形（ADR-034）；=,= 一律终止原子（Rust lexer 与自举读取器同口径）。
10. *旧合同适配*：精确除法后 =(/ 7 2)= 是 =7/2=、=(/ 1)= 是 =1=；=()= 是 nil 后空表为假（=(if '() 1 2)= → 2）；map 空结果、str-join 空集合、apply 空参数表都印 nil。合同侧新增 =zio_core::num= 再导出（BigInt/Ratio）——数值塔的公开面。
11. *产物与站点*：wasm 引擎与 npm 身份随本轮重建（0.7.0 · feat/cl-semantics）；wasm 探针 19 条全绿（含 REPL 历史通道：成功移位、错误入 =*e= 且不移位）；站点内容图快照随语言参考的数值章改写刷新。
12. *迁移审计的漏网面*：第一轮语义迁移审计扫的是 libs／examples／站点内容，**漏了 =apps/server/=**——精确除法后三处「要整数商」的地方会拿到有理数：OIDC 的 base64url 与十六进制位分解（=subs= 的下标变成有理数 → 令牌编码坏掉，登录面）、发行快照的体积行、会话 cookie 的 Max-Age。补 =oidc--idiv=（floor 除法，保截断语义）与两处显式 floor；实测对着 Node 的 =Buffer.toString('base64url')= 与 =toString(16)= 全等。教训：语义翻转的审计必须按**代码目录**列全（.zio 源的所有宿主目录），不能按「已知的库」列。
```

**ADR-054**

```text
*状态：已采纳；待实施（P00、P02、P03）。*
```

**ADR-055**

```text
*状态：已采纳；待实施（P00、P01）。*
```

**ADR-056**

```text
*状态：已采纳；待实施（P01、P04）。*
```

**ADR-057**

```text
*状态：已采纳；待实施（P05）。*
```

**ADR-058**

```text
*状态：现行兼容合同已采纳；新数据模型已裁决（ADR-069 收编 L05），目标语法随实现定稿。*

1. 保持五种现行语义，Rust reader 与 Zio reader 的行为一致。ADR-053 规定的点对、空表与数值语义继续适用。*（冲突指向：旧 =#(…)= 向量拼法与旧 =#{…}= 集合拼法已由 [[#adr-097][ADR-097]] 决定 7 清退，唯一读法为 =[]=／={}=／=#()=。）*
2. Set、Record 和 Array 的模型合同先确定值/身份、相等、哈希、打印重读与序列化。相等的可哈希值应有相同哈希。新增表示遵守 ADR-040 的 Value 体积与 wire 纪律；既有镜像保值读取或按版本明确拒绝。
3. Record 可考虑构造形式、新 dispatch 或重分配现有 dispatch。裁决依据是可读写往返、与 CL 的一致性和全仓迁移成本。目标语法与独立 Set 表示须在采纳后才进入实现。*（冲突指向：目标语法已由 [[#adr-097][ADR-097]] 决定 8 裁决为对象构造语法 =#{ClassName :key expr}=；Record 不新增类型，仅作受约束不可变类方向研究，见该条决定 12。）*
```

**ADR-059**

```text
1. =defun= 与 =defn= 统一绑定函数命名空间。=defmacro= 使用独立的宏命名空间。迁移先盘点值位裸名、模块导出和高阶调用，合同覆盖 =#'=、词法遮蔽和宏展开。
2. 头位名称查不到函数时是否读取值槽仍待裁决。保留回退可兼容局部变量中的函数调用；采用严格 Lisp-2 则需要迁移到显式函数调用。该裁决与 =defn= 的槽归属分别验收。
3. 多值使用显式 VM 调用协议，表达零值、单值和多值。现有消费形式、主值选择及 REPL 展示继续按 ADR-050 验收。Native、FFI、Fiber 与运行时控制边界各自增加合同。镜像记录函数 ABI；活动栈保留现有镜像边界。
4. ABI 实现前裁决 CL 非局部控制和 =call/cc= 各自的保值规则。CL 的 =throw= 与 =return-from= 可传递多值；续体是否携带多值影响恢复快照、重入与宿主返回约定。裁决前沿用 ADR-050 的续体合同。
```

**ADR-061**

```text
*状态：已采纳（语义裁决）；syntax object 卫生层分三阶段落地，未落地前现行合同继续有效。裁决 OPEN-1。*
```

**ADR-062**

```text
*状态：已采纳（语义裁决）；**运行期实现已集成主 checkout（2026-11-30，待合并）**——Env pending 状态、三面 UninitializedBinding、局部 scope 预留、VM begin-definition wire/compiler 路径、defvar 条件初始化与 catch 类别；`uninitialized_binding_contract.rs` 14 条通过（含顶层/作用域前向引用分界与重定义初始化式读 pending），toolchain 与 catch 类别合同通过。警告级静态诊断仍按决定 3 分阶段排期。裁决 OPEN-2。*
```

**ADR-063**

```text
*状态：已采纳·已落地（2026-11-28：unwind-protect 一次性合同落地——放电标记 + 重入边界补执行，dynamic_wind_contract 13 测含改判后的重入轨迹；dynamic-wind 重放为既有实现。发现逃逸通路 extent 钩子覆盖缺口 G1，见 00 章登记。裁决 OPEN-3。*
```

**ADR-064**

```text
*状态：已采纳·已落地（2026-11-28：termination_priority_contract.rs 六测——清理内预算耗尽折叠、终止直达宿主、无清理形态不变；结构上清理本就只耗剩余预算、无补发。裁决 OPEN-4。*
```

**ADR-065**

```text
*状态：已采纳（语义裁决）；实现合同已冻结（ADR-079 屏障合同收口：四关卡、invoke 点清单、统一错误形状、Capability 会话例外位），**落地实现已集成主 checkout**（2026-11-29：barrier.rs 域机制 + 入口词表四词 + ContinuationEscape=位 5 会话发布守卫 + rs/js/py/wasm 四面合同 23 条新测；只标记用户 call-cc 捕获，ADR-043 的 pending/pause 快照不标记），待合并。裁决 OPEN-5。*
```

**ADR-066**

```text
*状态：已采纳·已落地（2026-11-28：VM 编译器对一切非尾调用打封印标记、AST 面消费点封印、meta 面 funcall 拦截闭合宿主调用发散；multiple_values_contract 28 测含 ADR-066 六测。裁决 OPEN-6。*
```

**ADR-067**

```text
*状态：已采纳（语义裁决）；调度器接入分阶段，未落地前同步急切求值的现行合同（FIX-CONC-1 三面钉绿）继续有效。裁决 OPEN-7。*
```

**ADR-068**

```text
*状态：已采纳（语义裁决）；**实现已落主 checkout（2026-11-30，待合并）**——类身份/修订模型（=ClassIdentity=／=ClassVersion=／=MigrationPlan=，class.rs/object.rs）、=update-class= 事务（diff → 兼容性检查 → 原子指针切换，缺迁移函数即拒绝回滚）、惰性实例迁移（首次触达升级、迁移失败则留在旧版本并报错）、在途版本钉（分派解析时钉帧，提交不影响在途调用）、槽声明类型（=:type=）参与 diff；三面（AST/meta/VM）共用同一事务核心，=update_class_contract.rs= 10 条通过，=zos_contract.rs= 的重定义段改写为新合同后 10 条通过。决定 4 的「跨版本共享引用」以「新旧版本实例可同时存在、未触达者仍是旧版本、跨版本读写经迁移函数定义的槽映射」落地。裁决 OPEN-8。*
```

**ADR-069**

```text
*状态：已采纳（语义裁决）；**实现已落主 checkout（2026-11-29，待合并）**——独立 Set 值类型（value.rs 的 Set 表示 + collections.rs 原生面 + reader/image 往返 + core.zio/stdlib 收敛 + libs/std/persistent.zio 的 Set 语义对齐）。合同 `collections_set_contract.rs` **15 条已通过**：Set 读写/类型/无序相等/哈希键互换/镜像往返；conj 与 into 对 list/vector/Set/map/nil 的目标和来源矩阵及拒绝形状；disj/contains；默认 sort 三同质域与混域拒绝；persistent Set 行为一致。收编 ADR-058 决定 3 的 L05 裁决与 12 章 FIX-LIB-1。

1. 采纳独立 Set 值类型：真持久化集合，O(1) =conj=/=disj=；相等的可哈希值有相同哈希（ADR-058 决定 2）；=#{…}= 读法产出 Set、打印按读法往返；=set?= 谓词、=type-of= 正名。Set 的相等/哈希/序列化合同在实现前落字。*（冲突指向：Set 读法与打印往返已由 [[#adr-097][ADR-097]] 决定 7、11 改写——唯一 Set 读法为 =#()=，旧 =#{…}= 清退并让位给对象构造语法 =#{ClassName :key expr}=；Set 值类型本身与本条决定 2–7 不变。）*
```

**ADR-070**

```text
*状态：已采纳·已落地（2026-11-28：reader dispatch、Display、语法节点通道、meta 标量通道、wire/image 全链 + 合同 nonfinite_float_contract.rs + 三面 conformance）。收编 02 章 OPEN-VAL-A、03 章 OPEN-NUM-A。*
```

**ADR-071**

```text
*状态：已采纳·已落地（2026-11-28：正式合同 nonfinite_float_contract.rs + conformance 03 章 008/009/010）。收编 03 章 OPEN-NUM-B 与 VERIFY-NUM-1。*
```

**ADR-072**

```text
*状态：已采纳（语义裁决）；迁移分阶段，未完成前现行回退合同继续有效。收编 ADR-059 决定 2。*

1. 采纳严格 Lisp-2：头位只查函数命名空间；值槽中的函数值必须经 =funcall=/=apply= 显式调用；头位查不到函数 → 类型化错误（含「值槽存在同名值」的提示信息），不是静默回退。
2. =#'= 语义按 ADR-059 保持；词法遮蔽、宏展开内的头位解析同一条款。
3. 迁移三步：①盘点全仓值位裸名调用；②机械迁移为显式 =funcall=（含站点与示例语料）；③回退路径摘除并改类型化错误。
4. 合同清单：头位函数/头位值×funcall、值槽同名提示信息、宏展开内头位、=#'= 与遮蔽；与 =defn= 槽归属（ADR-059 决定 1）分别验收。
```

**ADR-073**

```text
*状态：已采纳·已落地（2026-11-28：VM 续体快照含 values 寄存器状态，=multiple-value-call= 重入通道投递全值，单值位置取主值；pause/restore 与 effect resume 镜像边界保持单值；合同 multiple_values_contract.rs ADR-073 两测。收编 ADR-059 决定 4。*
```

**ADR-074**

```text
*状态：已采纳。细化 ADR-060 决定 3 的冻结口径。*
```

**ADR-077**

```text
*状态：已采纳（语义裁决）；enum 默认表示即现状零迁移，native-64 优化层凭实测立项（ADR-040 同门）。修订 ADR-040 约束行。五段全文（现状盘点/候选空间/迁移影响/风险）存 [[drafts/adr-077-value-repr.org][adr-077-value-repr.org]]。*
```

**ADR-078**

```text
*状态：已采纳（语义裁决）；基线轨 = 现状架构零迁移，本 ADR 无实现项。五段全文存 [[drafts/adr-078-gc.org][adr-078-gc.org]]。*
```

**ADR-079**

```text
*状态：已采纳（语义裁决）；栈架构零迁移（捕获即拷贝定版）；屏障合同与 G1/G2 实现已集成主 checkout（2026-11-30，待合并）：五行逃逸矩阵、dispatch-marker ABA 修复、restart 双报归因；capture anchors 与深度扫描已测并记入 `benchmarks/history/capture-anchors-2026-11-30.md`。本文仍是 ADR-065/067 两行实现合同的冻结依据。收编 00 章 G1/G2、ADR-065 实现合同与外部 uncloneable 屏障提案。五段全文存 [[drafts/adr-079-stack-cont.org][adr-079-stack-cont.org]]。*
```

**ADR-080**

```text
*状态：已采纳（语义裁决）；**三面已落地（2026-11-30，AST/Meta/VM 全覆盖）**——注释归附（reader/doc.rs）、def 族提升表、=(documentation x)= / =(set-documentation x doc)=、wire 往返与 =--strip-doc= 均已在 AST、Meta（interpreter.rs + evaluator.zio）与 VM（compiler.zio + vm/{types,convert,wire,loader,engine}.rs）三面一致实现；=docstring_contract.rs= 14 项合同全部三面通过。五段全文存 [[drafts/adr-080-docstring.org][adr-080-docstring.org]]。*
```

**ADR-081**

```text
*状态：已采纳（语义裁决）；**实现已落主 checkout（2026-11-30，待合并）**——目标解析两种类型化失败（=GenericFunctionNotFound=／catch 类别 =symbol-not-found=；=NotAGenericFunction=／catch 类别 =type-error= 且带 =defgeneric= 指引），三面共用同一解析入口（=zos/gf.rs::resolve_method_target=）；新合同 =amop_contract.rs= **六条三面通过**（跨模块扩展可见／缓存失效／在途固定／歧义／目标解析两形态／内建扩展点预留）。09 章 R-ZOS-03 增「扩展点权限」段、R-ZOS-04 注明反射面读到的是全局方法集。Wave C 第一项。五段全文存 [[drafts/adr-081-amop.org][adr-081-amop.org]]。*
```

**ADR-082**

```text
*状态：已采纳（语义裁决）；**实现已落地（2026-12-01）**——新增 =langs/core/src/cffi.rs=（构建期桥生成与审计、Tier1 显式标量/字符串/缓冲/不透明句柄映射、禁止类型拒绝、显式释放与镜像拒绝、能力 fail-closed）与 =barrier::Boundary::CCallback=（=:c-callback= 入 ADR-079 invoke 清单，禁止跨线程回调）；=cffi_contract.rs= 9 项合同通过。Wave C 第三项。五段全文存 [[drafts/adr-082-cffi-tier1.org][adr-082-cffi-tier1.org]]。*
```

**ADR-083**

```text
*状态：已采纳（语义裁决）；**实现已落地（2026-12-01）**——内联与文件模块三面等价（并顺带闭合 meta 面 =require= 冲突检测与定义中循环引用两处 =FACE_GAPS= 挂账，模块面现三面零分歧）；补齐 =tests/conformance/10-modules/006..010= 一致性用例；新建 =module_contract.rs= 8 项合同三面通过。Wave D 第二项。五段全文存 [[drafts/adr-083-module-contract.org][adr-083-module-contract.org]]。*

1. *两种形态都是一等形态，且必须两执行面等价*：内联 =(module …)= 与文件模块都在合同内，任何形态在 AST/meta/VM 三面的可观察行为必须一致——分叉是缺陷不是方言。VM 执行器必须补 [:module] 指令处理。
2. *静默失效一律禁止*（硬条款）：任何形态在某执行面「什么都没发生」（导出面空、限定调用 symbol not found、module-exports 空）都属缺陷；补指令前 VM 路径遇内联 module 必须显式类型化错误而非静默跳过——先止血再补齐。
3. *导出面合同冻结*（R-MOD-02 现状即合同）：导出面 = :export 子句 ∪ (export name…) 调用；导出名必须自有绑定，继承名不可导出（错误形态已定）；未导出名从模块外不可见（含 :refer 显式点名）。
4. *注册语义冻结*（R-MOD-01 现状即合同）：定义完成即注册；同名重注册替换旧模块且即刻可见，旧引用别名不自动跟随。
5. *包与模块边界冻结*（R-MOD-10 现状即合同）：包管符号身份（intern），模块管代码装载；两者不合并、不互相代理。
6. *脚本模式授权面定版为「无」*（R-MOD-11 从「未定义」升必须）：普通脚本模式不得假设存在任何宿主配置读法（argv/config/进程/网络均不在内）；宿主能力授权路径只存在于 --app 装载面；脚本要读配置走显式参数或显式授权入口——具体形态与 ADR-084（unbound-capability 解耦）同批裁决。
7. *conformance 覆盖补齐*：R-MOD-06/07/08/09 各补至少一条；并补「两执行面等价」双面用例（同一内联 module 在 AST 面与 VM 面的导出面与限定调用结果相同）。
8. 合同清单：内联 module 两面等价一条；VM 面遇未支持 module 形态报类型化错误（不得静默）一条；导出面并集语义一条；自有绑定校验一条；未导出名不可见一条；同名重注册替换即刻可见一条；脚本模式无宿主授权一条；包模块边界一条。实现影响：vm/engine.rs 增 [:module] 指令处理（注册 + 导出面 + 限定名解析）；compiler.zio 的 zc-module 发射面按对齐后的指令微调；10 章 R-MOD-01/02 补「两面等价」、R-MOD-11 升级级别、更新覆盖表；新建 module_contract.rs 钉八条。
```

**ADR-084**

```text
*状态：已采纳（语义裁决）；**实现已落地（2026-12-01）**——=Capability= 增 =Argv=6=/=Exit=7= 并取消并行 =ScriptGrants=，=RunResult.capabilities= 与 =EvalContext::capabilities()= 可内省，脚本面 =host/argv= / =host/exit= 始终绑定且缺权在调用点报 =capability-denied=（归 =error= 类别，不再报 =symbol-not-found=），未知 =--grant= 仍由启动器拒绝；=capability_contract.rs= 6 项与 =script_grants_contract.rs= 5 项通过。Wave D 第三项。五段全文存 [[drafts/adr-084-unbound-capability.org][adr-084-unbound-capability.org]]。*
```

**ADR-085**

```text
*状态：已采纳（语义裁决）；**实现已落地（2026-11-30）**——单一类型判定入口 =is-a=（按类身份 + C3 CPL + 已提交修订）、槽协议五态（未绑定槽读出 =UninitializedBinding=、=:initform= 实例创建时求值、=:initarg= 优先且后者覆盖）；=type_hierarchy_contract.rs= 6 项（覆盖 7 条合同）三面通过。Wave D 第四项，收 0.7 战役挂账 #73 第三项。五段全文存 [[drafts/adr-085-type-hierarchy-slots.org][adr-085-type-hierarchy-slots.org]]。*
```

**ADR-086**

```text
*状态：已采纳（语义裁决）；实现已落主 checkout（core.zio 展开改 labels + 合同重写），待合并。Wave A 补裁条目：ADR-059 决定 7 与 ADR-072 决定 1 在 letfn 一个名字上的交叉点收口。五段全文存 [[drafts/adr-086-letfn-function-namespace.org][adr-086-letfn-function-namespace.org]]。*
```

**ADR-087**

```text
1. *彻底 Lisp-2（取代 ADR-044 决定 2 值槽回退）*：头位符号严格按「词法函数槽 → 当前模块函数槽 → 导入函数槽 → prelude 函数槽 → 类型化错误」解析，永不回退读值槽。全部 211 原生函数、defn（改写函数槽）、defgeneric/defmethod、defmacro/defsyntax、flet/labels/letfn 全部进函数槽；删值槽重复旧实现。参数位函数一律写 =#'=；线程宏新增 =(-> x (call f a))= 调用值槽函数。参数表保留 CL 括号与向量双形态，但 =&optional=/=&key= 的 =initform= 改为按序惰性求值并卫生脱糖；=let= 维持并行、=let*= 顺序。
```

**ADR-088**

```text
*实施增补注（2026-12-12，退出钩子）。* 动态 wind 的 `after` 钩子在正常退出与错误/取消 unwind 两条路径上都作为**同一 VM 循环内的普通调用帧**执行（ADR-043 S1 的嵌套 `call_value` 路线不再用于钩子）：钩子的返回值被丢弃，调用方的体交付值（含 ADR-050 多值）保留，被中断的 episode 在钩子返回后按原 owner 深度与 `winds_popped` 继续。由此允许一种精确的收窄：钩子内的 `perform` 若命中的处理器**恢复**（resume），不需要 handle exit，转移在原循环落点，钩子剩余的清理形式照常执行；若处理器**decline**或体端投递需要不可达的 handle exit，仍在投递点以既有 S1 类型错误拒绝。`before` 钩子的重入补偿与 `unwind-protect` 清理仍走嵌套路线；钩子期间禁止挂起（`cleanup-suspension-refused`）。`(try body (catch ...) 尾随形式)` 曾把 catch 当普通体表达式静默丢弃；三面（Rust `do_try`、自举 `zc-try`、元求值器 `zi-e-try`）现改为编译期 `invalid-form` 拒绝，非尾部 `(finally ...)` 仍保留为普通表达式。
```

**ADR-096**

```text
*待决*：多 arity 能力保留，但表面与分派策略待决——目标形态下 =([x y] z)= 既可能是「两个参数：首个按 =[x y]= 解构，次个绑定 =z=」，也可能是「旧式双参数分支：=[x y]= 为参数表，=z= 为函数体」，重叠未裁决，既有能力不得先行删除；Set（=#{…}=）与对象读取记法保持现状待决。*（已裁决：本段两条待决由 [[#adr-097][ADR-097]] 收编——多 arity 表面与分派见该条 A 组决定 1–6，Set 与对象读取记法见该条 B 组决定 7–11；模块交互与嵌套边界仍待决，本条决定 7 的「交互与嵌套边界待决」不变。）*
```

</details>

## M0 工程线状态（2026-12-04）

| 任务 | 状态 | 说明 |
| --- | --- | --- |
| 合入 `feat/zio-v0.1-s1-s2`（S1/S2 全门验收基线） | 已完成 | `main` 快进至 `5f84d33`：S1 标签化 handle 子句 + S2 动态效应身份与 callable helpers，效应合同全绿合入 |
| 顶层临时目录清理（`.cargo-home/`、`.dsh-tmp/`、`.toolchain-backup/`、`packs.zio`） | 已完成 | 上层 `zios/` 未追踪残留；小文件快照登记于项目 Notes 后删除 |
| `tools/` 过时脚本清理 | 已完成 | `md2org.mjs`、`test-org-cjk.mjs`、`record-vm-baseline.sh`、`test-record-vm-baseline.sh`、`test-benchmark-contract.sh`、`live-lab.{html,mjs}` 删除；基准统一收口 `just bench`；`a01-browser-harness.mjs` 迁为 `langs/cli/tests/browser-harness.mjs`（`bundle_contract.rs` 仍消费） |
| `docs/plan/` 收敛 | 已完成 | `history/`（59 份）与六份并行计划删除，全文在 git 历史；活文档收敛为 `roadmap.md` + `current.md` + `status.md`；语言章节计划迁 `docs/design/`，ESP32 存档迁 `docs/design/drafts/` |
| `contribs/tensor`、`contribs/python` 解耦 | 已完成 | `contribs/python/zio-lang` 退出 workspace（独立 `Cargo.lock` + 独立门禁 `just test-contribs`）；`contribs/tensor` 纯 Python 单测走同一独立门禁；两者源码保留 |
| `justfile` + 统一整合报告 | 已完成 | `just check` / `test-unit` / `test` / `test-self-host` / `build-wasm` / `test-contribs` / `bench` / `verify` / `release-check`；`tools/verify.mjs` 每次运行产出 `target/reports/latest.{md,json}` |
| CI 对齐 | 已完成 | `.github/workflows/ci.yml` 各步调用 `just`；Python/tensor 独立 job |
| 首版语法文档（语言线，联合裴相） | 待门下复验 | 总纲合并且 M-1~M-4 已核销，`docs/book/` 七章全特性文档集及导读已落盘并通过 21/21 CLI 实跑与 org-lint，待顾门下复验放行 |

## 已知债务（不阻断 M0，登记追踪）

- `clippy::result_large_err` 已加入 lint 白名单：S1/S2 后 EvalError 体积变大（211 处触发，集中 contribs/native）。M1 error 表达层收缩（Box 化）后摘除。
- `docs/design/adrs.org` 正文中的历史语境引用部分指向已清理的 `docs/plan/history/`：全文均在 git 历史，M1 目录规范化时一并改为历史提交锚点。
- 站点 `apps/site/public/data/site-content.json` 为构建产物，随下次 `apps/site` 资产构建刷新。

## 下一步（M1 预告）

1. ADR-087 Phase 2 剩余项 → Phase 3（`/` 路径模块）→ Phase 5（特殊形式 59→18）；VM 单执行面（退场 `interpreter.rs`）。
2. 目录与模块规范（M1 末尾原子 PR）。
3. 历史净化：本地 `git bundle` 冷备份 → Shuzhi Li 二次确认 → 压缩 `main`、清理旧 Tag/Release → `v0.1.0` 首发。

## ADR-088 效应重设计（2026-12-04 采纳）

[ADR-088](../design/adrs.org#adr-088) 已于 `general#58` 获 Shuzhi Li 采纳，并于同日收敛为最终定案形态（纯 CL 参数表 + 子句局部函数槽 `resume` / `#'resume` + `&result` + `(&once ...)` + `&shallow` 同步卸载 `&result`），实施待排期。复核基线为本地 `main@d00331b`，与草案来源一致，含 `5f84d33` 的 S1/S2。当前 CLI 可运行标签化子句、单值恢复和符号／关键字身份。已采纳的最终语义及逐项验收条件见 [ADR-088 全文](../design/drafts/adr-088-effect-kernel-v2.org)。

| 顺序 | 前置与交付 | 最小验收 |
| --- | --- | --- |
| 1. 固定基线与局部止血 | 固定当前合同行为及 release 成本锚；单独处理外层 exit 的重复克隆时保持现行行为 | 效应、完整续体、暂停、Fiber、宿主屏障定向合同；独立扫描外层深 N、局部深 d、值数 v 与证据条数 h，记录分配、拷贝和帧峰值 |
| 2. 文法和编译器 | 引入一等 handler、词法与类身份、状态和多值；在 VM 路径切换前固定旧源码迁移策略 | AST/自举解析只保有一份语法规则。CLI 覆盖括号／向量／nil、求值顺序、卫生、C3/热更新和信号点协议；跑自举固定点 |
| 3. Evidence 与 Prompt | 接入相对坐标、Tier 0–2、返回适配器；与 Extent/Fluid、ParkEffect、ADR-032 及完整续体联合收口 | 拆开测门禁、部分挂接失败、跨 Fiber 清理与 Fluid、带状态与返回的尾链。旧回调、镜像和控制转移合同回归 |
| 4. 局部连续值段与 Tier 3 | 依赖 Prompt 及 GC 根面就绪；动字节码时联动 wire、重建 WASM 与旧制品兼容验证 | 独占段零复制、共享段单次值区复制、帧级 CoW；release 同口径基准、内存与 GC 检查 |

本轮基线复验（Linux，本地 `d00331b`）：

- `cargo build --locked -p zio-cli` 退出 0。用新构建的 `target/debug/zio-cli -` 分块运行手册第 3 章，4 段当前示例的 stdout 逐字匹配。手册与总纲各 1 段 ADR-088 示例在旧 VM 分别报子句形式非法、找不到 `handler`，符合语法边界。
- `RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test contracts -- effect_contract::` 退出 0，55 项通过。用同一构建的 `contracts` 测试二进制，以 `--quiet` 分别过滤 `continuation_contract::`、`dynamic_wind_contract::`、`multiple_values_contract::`、`pause_resume_contract::`、`update_class_contract::`、`continuation_barrier_contract::`、`scheduler_contract::`，另 123 项通过。
- `emacs --batch -Q` 对 8 份改动 Org 注册 Zio 为 Lisp 源块模式后执行 `org-lint`，新草案零诊断，改动零新增诊断。3 份旧设计文件共 48 条既有诊断保留；新增文件链接及锚点均可解析。`RUST_MIN_STACK=134217728 bash tools/project-status.sh --check` 退出 0。
- 本轮为文档复核。ADR-088 的新行为、性能目标与发行制品留待实施后验收。

paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530` 在本会话无可用接口，未同步；T-39/T-41 为归档背景。

## ADR-089 / ADR-090 / ADR-091 / ADR-092 / ADR-093 协同定案（2026-12-04）

在 [ADR-088](../design/adrs.org#adr-088) 基础上，同日完成五项关联设计裁决（其中 ADR-089/090/091/093 为*已采纳语义裁决*，ADR-092 为*已采纳方向*，均待随 M1–M4 分阶段排期实现）：

- [ADR-089](../design/drafts/adr-089-zos-amop-assembly.org)（已采纳）：ZOS 完整 AMOP 五大协议族与完整分派失效合同（`gf_dispatch_epoch` + 快路径位图）、双轨局部装配（词法 `with-syntax` + 动态 `Layer` 增量叠放于恢复点外链 + `Assembly`）、精简槽语法（`:init` 显式 `:arg` 跳过、`:scope :class` 一次初始化与回滚、`:readonly` 守门、保留 `:reader`/`:writer`/`:accessor`）与缩写全大写命名规范（`IOStream`、`TCPSocket` 等）。
- [ADR-090](../design/drafts/adr-090-foreign-blocks-toolchain.org)（已采纳）：固定词法外语／DSL 块 `#<tag>(params?)<delim>...<close-delim>#`（显式参数头、对称升级定界、Reader 零执行）、外部编译器收敛至 `package.zio` + 授权 Toolchain Profile + `zio.lock`（完整编译输入内容寻址缓存且命中必复核授权与摘要），以及 `R-FFI-07` 五入口 Continuation Barrier 同步。
- [ADR-091](../design/drafts/adr-091-effect-first-io.org)（已采纳）：Effect-First 文件与流 IO（统一 ZOS `IOStream`、`FSEffect`/`StreamEffect`/`ConsoleEffect`/`NetEffect`、`read-text`/`write-text` 主名保留 `slurp`/`spit` 别名、`:atomic` 原子提交点与旧文件完整、`with-file` 套用 `Extent(:cleanup :once :reentry :deny)`、根级 `HostIOHandler` 覆盖最终打开对象与 `FSRename` 两端、同步 Tier 0 与异步原 VM 线程 `ParkEffect`/等待表独占交接所有权）。
- [ADR-092](../design/drafts/adr-092-tiered-scheduling.org)（**已采纳方向**；编程主面偏好与 L3 发行形态及便携任务糖留待实施前细化）：四级分层调度架构（L0 纤程 Reduction 软抢占 + Reactor 融合 → L1 Share-Nothing 多 VM 线程池 + 未启动任务窃取 + 传递验证 `Transferable`/`transfer!` → L2 多进程隔离池 + Shm 数据面 + `SIGKILL` 硬取消 → L3 基于 `.zioge` 摘要的分布式 Actor/DAG + `SimClusterAssembly` 确定性仿真器；前置与演进阶段见 [roadmap.md](roadmap.md)）。
- [ADR-093](../design/drafts/adr-093-lisp-native-type-system.org)（已采纳；修订 ADR-085 决定 1、2、7、9）：Lisp 原生渐进类型系统（零 Reader 改动与 `defun`/`let`/`loop` 原貌不变；L1 一等类型代数与 `defprotocol`/`satisfies?` → L2 模块头 `typecheck`/`safety`（`R-MOD-13`）、顶层与块首统一 `declare`、`(the T expr)`、Occurrence Typing、可判定 `:effects` 闭环与绑定纪元的传递不可变容器 O(1) 类型证人 → L3 保持 `R-NUM-03` 溢出语义等价的 VM/M4 拆箱与槽直读去虚化；演进阶段见 [roadmap.md](roadmap.md)）。

## M1 三切片集成定向验收（2026-12-05）

本节只记当轮实跑：集成代理 FinalAcceptance 在共享树 `main@fcde92e` 之上的未提交工作树上执行，Linux x86_64，`RUST_MIN_STACK=134217728`，cargo 一律 `--locked`（`Cargo.lock` 全程 SHA 未变）。测试二进制各构建一次后直接并行运行，不经 cargo 锁。日志根 `target/acceptance-logs/20261205T0548Z/`（下文路径相对日志根）：根目录是格式化前的首轮，`r2/` 是 `cargo fmt --all` 之后从最终源码重建的终轮，以下数字均取自 `r2/`。

**阶段验收范围**：三个切片本轮只做定向合同与快速门，不是全量门，也不是发行验证。

| 切片 | 本轮验收面（均已实跑） | 明确不在本阶段 |
| --- | --- | --- |
| Reader（ADR-090 原始外语块，双 Reader 与 formatter） | `reader_dispatch`／`lexer_literal`／`syntax_atom`／`meta_interpreter` 合同；core fmt 单元；CLI `fmt_contract`；conformance 入口（含新增 4 例） | 外语块的工具执行与编译装配、`conformance_three_face_contract`、语料级 formatter 回归 |
| 槽／ZOS（ADR-089 槽语法、ADR-087 决定 3 实例身份与别名共享） | `zos`／`update_class`／`type_hierarchy`／`amop`／`image`／`zioge`／`heap_lifecycle`／`package` 合同；wire 相关 `vm_frames`／`toolchain`；`zio-core --lib` 单元 | `contracts` 二进制其余 708 例、LSP、Python／tensor 贡献包 |
| Park／Extent（ADR-088／091／092：挂起、取消、Extent、Fiber 身份） | `extent`／`scheduler`／`task_cancellation`／`control_transfer`／`effect`／`continuation`／`continuation_barrier`／`dynamic_wind`／`future`／`termination_priority`／`pause_resume` 合同；`self_hosting` 非 ignored | release 三阶段 fixed point、多线程双 scheduler 并发 `run!`、性能与内存口径 |

**本轮红灯与处理**：

- 首次构建 `cargo test --locked --all-features -p zio-core --lib --test contracts --test self_hosting --no-run` 退出 101（`01-build-core.stderr`）：`langs/core/src/value.rs` 的旧单元测试仍直调 `instance.slots.insert`，而槽切片已把 `ZosInstance.slots` 改为 `RefCell<HashMap>`（E0599），整个 `zio-core --lib` 目标无法编译。经 Main 指示改写为 `test_object_clone_shares_the_cell_and_distinct_instances_differ`（clone 共享同一 Gc、身份相等、独立构造的实例身份不同），并把 `Clone for Value` 注释里的 ADR-067 误引改为 ADR-031。
- `cargo fmt --all -- --check` 退出 1：25 个切片文件共 102 处 diff（`50-fmt-check-before.log`）。经 Main 授权执行 `cargo fmt --all`，恰好重写这 25 个文件（`50-fmt.log`），复查退出 0。

**终轮实跑**（格式化后重建；`r2/60-round2.log` 汇总，构建开始后无源码文件变更，源码指纹前后一致）：

| 命令 | 结果 | 日志 |
| --- | --- | --- |
| `cargo test --locked --all-features -p zio-core --test contracts --test self_hosting --no-run`；同参数 `-p zio-cli --test fmt_contract --test conformance_contract`；`cargo test --locked --all-features --workspace --lib --no-run` | 三步退出 0 | `r2/04-build-core.exit`、`r2/05-build-cli.exit`、`r2/06-build-lib.exit` |
| `<contracts 二进制> <模块>:: --test-threads=4`，25 个过滤、4 进程并行 | 447 通过／0 失败／0 ignored，25 个退出码全 0：extent 17、scheduler 35、task_cancellation 7、control_transfer 9、effect 55、continuation 24、continuation_barrier 17、dynamic_wind 18、future 13、termination_priority 6、pause_resume 10、reader_dispatch 19、lexer_literal 12、syntax_atom 2、meta_interpreter 18、zos 31、update_class 20、type_hierarchy 6、amop 6、image 29、zioge 17、heap_lifecycle 13、package 28、vm_frames 5、toolchain 30 | `r2/10-contract-*.log` |
| `<zio_core lib 二进制>`（全部单元） | 224 通过／0 失败，退出 0 | `r2/21-core-lib-all.log` |
| 同上，过滤 `fmt::` | 20 通过／0 失败，退出 0 | `r2/22-core-lib-fmt-units.log` |
| `zio_proc`／`zio_py`／`zio_js`／`zio_host` 的 lib 测试二进制 | 各 0 个单元测试，退出 0 | `r2/25-lib-*.log` |
| `<self_hosting 二进制>`（非 ignored） | 2 通过／0 失败／2 ignored，退出 0 | `r2/20-self-hosting-nonignored.log` |
| `<fmt_contract 二进制>`（CLI fmt） | 6 通过／0 失败，退出 0 | `r2/23-cli-fmt-contract.log` |
| `<conformance_contract 二进制>`（manifest 78 条用例，含新增 4 例） | 4 通过／0 失败，退出 0 | `r2/24-cli-conformance-contract.log` |
| `target/debug/zio-cli tests/conformance/01-notation/00{6,7,8,9}-*.zio`（新增 4 例直跑） | 3 例 output 逐字匹配；1 例退出 1 且 stderr 含 `unterminated raw foreign block`；0 失败 | `r2/26-conformance-new-entries-direct.log` |
| `target/debug/zio-cli 27-extent-slot-native.zio`（wasm smoke 的原生对照） | 退出 0，输出 `[true 99 42 [:body :exit]]` | `r2/27-native-probe.log` |
| `cargo fmt --all -- --check` | 退出 0 | `r2/51-fmt-check-final.log` |

**WASM 产物**：

- 重建前 `apps/site/public/wasm/` 唯一改动是 `zio_core.wasm`（SHA `f28afd7d12b39da6cd1aefe339461415355e3d948d43cac1ac07e0b7ac5653f4`，过渡产物）。两轮各从当时源码运行一次 `./tools/build-wasm.sh`（均退出 0）：格式化前得 `32cf453153cdf5c6816c3662d7c83a6248ad2a8343016270bed9e4935f065e41`（`30-build-wasm.log`），格式化后的终轮得 `d205c62bd717296047d43956ddef278be31efc9ebb836dbd87b15ee452b04d65`（`r2/30-build-wasm.log`、`r2/30-wasm-sha256.txt`）。`zio_core.js`、`zio_core.d.ts`、`zio_core.wasm.d.ts` 与 HEAD 一致。
- build stamp：`commit=fcde92eb95aceb0487c4628baddebc99c4a63d09 ref=main time=2026-12-04T08:50:09Z`；引擎 `build_info()` 为 `zio 0.7.5`、`target -wasm32`、`profile release`，与 `getBuildInfo` 的 version／commit／build_time 相等（`r2/31-engine-identity.step.log`，退出 0）。源码是 `fcde92e` 之上的未提交工作树（站点侧 `dirty: true`），提交后须再建一次，stamp 才与新提交对应。
- Node 两包合同：`node --test contribs/node/zio/package-contract.test.mjs` 1 通过、`node --test contribs/node/zio-core/build-info.test.mjs` 10 通过，退出 0（`r2/32-*.step.log`）。
- 新 bundle smoke（`33-wasm-smoke.mjs`，`r2/33-wasm-smoke.step.log`，退出 0）：`parse_zio('#js< return x; >#')` 返回语法树 JSON（`%raw-block`、`:js`、原始正文为一个字符串）；带参头同；`#js< return x;` 抛出 `zio-error`，消息含 `unterminated raw foreign block`。`eval_zio` 跑 extent＋槽用例得 `[true 99 42 [:body :exit]]`，与原生 CLI 一致：别名 `eq?` 同一实例、`:after` 钩子经别名写槽可见、`:cleanup :once` 钩子只跑一次。

**未覆盖（本轮未跑，如实登记）**：

- release 三阶段 fixed point（`self_hosting` 两个 ignored 慢门）：此前多次长门超时，本轮按要求不重开，**未完成**。
- 全量门：`contracts` 二进制其余 708 例、`conformance_three_face_contract`、clippy、`cargo test --locked --workspace --all-features` 全量、bench、浏览器 harness／bundle 合同、LSP、`just test-contribs`、站点构建与浏览器实跑。
- 平台只验 Linux x86_64 与 wasm32；编译期既有警告（如 `zos_access.rs` 的 `unused_mut`）未处理。
- paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530` 本会话确认无接口，未同步。

## Org 源块合同终轮验收（2026-12-05）

本节只记当轮实跑与既证事实。日志根 `target/acceptance-logs/org-syntax/`（下文路径相对日志根）：`01`–`04` 与 `audit-runtime.log` 为前轮记录，终轮日志在 `20261205T1100Z/`，不覆盖前轮。

**验收范围**：定向合同与快速门，不是全量门，也不是发行验证。`org_syntax_contract` 覆盖 `docs/book` 与 `apps/site/content` 的 ZIO_TEST 源块稳定合同；辅以 conformance 入口、定向 core 合同、fmt 与 clippy 定向门。

**前轮已过实跑（引用不重跑）**：

| 项 | 结果 | 日志 |
| --- | --- | --- |
| `cargo test --locked -p zio-cli --test conformance_contract`（manifest 校验 + 用例行为） | 4 通过／0 失败，退出 0 | `03-conformance-contract.log` |
| `RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test contracts --` 定向过滤（cl_compat／docstring／extent／future／reader_dispatch） | 84 通过／0 失败（1071 例过滤；21+14+17+13+19），退出 0 | `audit-runtime.log` |
| 同日志内 CLI 探针：ADR-080 文件头与紧邻注释的归属切分、ADR-087 复合头直执行与 `funcall` 指引、值槽符号头报 `HeadValueHint` 类型化错误 | 探针 exit=0，输出符合预期 | `audit-runtime.log` |
| `RUST_MIN_STACK=134217728 bash tools/project-status.sh`（generate） | 退出 0 | `01-status-generate.log` |
| `tools/project-status.sh --check` | 首轮退出 1（`docs/plan/status.md` 过期）；`status.md` 重新生成后复跑退出 0 | `02-status-check.log`、`02-status-check-rerun.log` |

**前轮未过（终轮须复跑确认）**：

- `cargo clippy --locked -p zio-cli --test org_syntax_contract --no-deps -- -D warnings` 退出 101：3 个 lint 错误（`collapsed_if` ×2、`repeat().take()` 可简写），位于 `org_syntax_contract` 测试目标（`04-clippy-org-syntax.log`）。

**经确认的偏差（已登记，不阻断）**：

- ADR-087 D1 规范要求非 fn／lambda／keyword 头类型化拒绝并给 `funcall` 指引（R-EVAL-14 只钉符号头）；实测复合值表达式头 `((identity #'ten) 3)` 当前可执行（求值 30）。记为已知偏差，终轮结果按实测登记。
- `%with-extent` 非法选项 panic 未重跑，沿用既有证据（已核销见下节：修复后 fresh CLI 报类型化 stderr）。

**终轮实跑（2026-12-05，日志 `20261205T1100Z/`，不覆盖前轮；全量 CLI features 主回归走 `just`，与默认 features 一致，未另跑 `--all-features` 门）**：

| 命令 | 结果 | 日志 |
| --- | --- | --- |
| `just test-org-syntax --nocapture` | 终值：22 通过／0 失败，退出 0，违例文件 0（`docs/book` 与 `apps/site/content` 均净）。前置红轮均为站点侧缺期望（`apps/site/content` 缺 `#+RESULTS:`：首轮 21 个违例文件、次轮 20 个，站点批量修复后转绿） | `10-org-syntax-contract.log`（红）、`50-org-syntax-contract-green.log`（RESULTS 批量修复后绿）、`70-org-syntax-contract-final-green.log`（ConvertSite 完成后最终绿） |
| `cargo fmt -p zio-cli -- --check` | 退出 0 | `11-fmt-check.log` |
| `cargo clippy --locked -p zio-cli --test org_syntax_contract --no-deps -- -D warnings` | 退出 0（前轮 3 个 lint 错误已修复） | `12-clippy-org-syntax.log` |

语料口径（终值，`70-` 日志）：111 个 `.org`（`docs/book` + `apps/site/content`），321 个 zio/lisp 源块，待执行 270（stdout 248／stderr 22），skip 51 条（fragment 14／host 15／planned 22，known-gap 0），违例文件 0。

**scope 与隔离证明**：语料目录固定为 `docs/book` 与 `apps/site/content`（`org_syntax_contract.rs:673`）；每块作为独立程序送入真实 CLI 新进程，cwd 是唯一临时目录（`current_dir(&work)`，`org_syntax_contract.rs:536`），环境剥离，唯一额外授权是 `libs` token 的 `--lib-dir <仓库>/libs`（`org_syntax_contract.rs:10`、`:532`）；隔离/实跑合同 `parallel_cases_have_independent_io_files`、`libs_token_loads_real_file_module_from_repo`、`runner_executes_cases_against_the_real_cli` 均通过。

**引用**：特性状态与已知偏差清单见 [feature-matrix.md](feature-matrix.md)（R-EVAL-10 `defconstant` 重定义 VM 面接受、`defvar` 已绑定名两执行面不一致、ADR-087 复合值表达式头可执行；`%with-extent` 未知选项 panic 当轮登记、同日已核销见下节）；Org 源块 authoring 口径入口见 [docs/book/index.org](../book/index.org)（`#+ZIO_TEST:`／`#+RESULTS:`／skip 四类）。

**已知真实缺口（非本轮预期错误，均为已登记偏差，按实测登记）**：`defconstant`／`defvar` 上述两面行为、复合值表达式头与 ADR-087 D1 类型化拒绝目标、Extent 非法选项 panic（当轮沿用既有证据登记，已核销见下节）。语料原 known-gap 1 条属 `apps/site/content/map/js-families.org` 向 `js/call` 传名称字符串的旧写法，与 Extent panic 无关；站点侧改为正确句柄并标 `host` 后，终轮 skip 为 host 15／known-gap 0。

**范围未验收**：生产 zioge `image save --root main` 预检仍失败，本节只记范围、不记验收；端到端因此改走源码 SSR（见下）。

**浏览器／Node 端到端补引（日志在日志根，写入前已核存在）**：

- `check-syntax.log`：源码 SSR，隔离重建图／资产，无头 Chrome 真实导航 `conditions`／`modules` 两示例页，32/32 检查通过（含 ≥1 真实禁用 host fragment、≥1 可点击负例、stdout 呈现 6 块、`:eval no` 块无执行按钮、无页面／控制台／请求错误）；maps 未逐页浏览。
- `ci-node-tests.log`：Node CI 17 通过／0 失败，已含第五条渲染用例（`data-zio-no-exec` 只在 pre 上，不重复到内层 code）。

**链接／结构核对**：本节两条相对链接（`feature-matrix.md`、`../book/index.org`）写入后已核实可解析；节结构为既有章节间的单一新增小节，未改任何既存节。

## Extent 未知选项诊断核销（2026-12-05）

`%with-extent` 未知选项由 panic 改为编译期类型化拒绝。根因是 Stage‑0 AST 的 tail-call 结果泄漏：自举编译器 `zc-with-extent` 从解析 `loop` 的尾位抛出未知选项诊断，该诊断被 AST loop 机制当作尾调用延后，宿主在 `into_value()` 封装处 panic（exit 101，"cannot convert TailCall … to Value"），诊断未能浮现。修复后 `do_loop` 区分尾位与非尾位：非尾位的真实尾调用在本层就地 `finish_call` 收口，不再把 `TailCall` 泄漏给消费者。fresh CLI 实跑 `(%with-extent {:on-exit (fn [] nil)} :body)`：退出 1，stderr `Error: invalid form: unknown %with-extent option :on-exit — known: :cleanup :reentry :before :after at line 1, col 1`（此前实证：同形 fresh CLI 退出 101 panic，历史语境保留于 [feature-matrix.md](feature-matrix.md) 已核销清单）。变更后定向回归 `let_loop_tail` + `extent` + `dynamic_wind` 46/46（0 失败）。手册负例合同：[docs/book/03-control-effects-errors.org](../book/03-control-effects-errors.org) §3.3.2 新增独立 stderr 块（沿 `#+ZIO_TEST`／`#+RESULTS` 既有写法，未改共享源码）。本轮不跑编译与整套 Org 门，集中验证由主代理执行。

## 共享树分项证据补记（2026-12-06）

本节只记各切片的实跑范围与日志来源，均为定向合同，不是全量门；后续结果由主代理追加。本会话不跑编译，不动 book/org runner，不改机器生成的 [status.md](status.md)。

- **包管理（ADR-087 D4；ForeignLockJoin 终轮，2026-12-06）**：合并复跑 `cargo test -p zio-cli --test package_manager_contract --test package_manifest_contract` **37/37 + 4/4**（package_manager 37，含 scoped `js_foreign` 3/3、两个真实 resolver 回归，强制同图／冻锁／edition 实跑通过；package_manifest 4；早前 34/34 轮按历史保留，当时的 `/tmp` 临时日志只存 manifest 4 项尾部，不作长期证据，计数以合并实跑输出为准）。fixture 修复后，缺失 foreign 条目／幽灵条目／约束不满足三类 drift 均具名拒绝且逐项断言锁字节未改写；offline 全绿：registry 索引整删后重装锁字节一致、`verify --offline` 自足重验保留制品、伪造摘要被 sibling 扫描按 `hashes to X, lock pins Y` 拒绝。连带修复：`parse_constraint` 接受 `^X` 简写（约束形尾参解析失败按名字拒，`2hot`/`@scope` 走裸引用）；`cmd_remove` 改为锁先算先写、清单最后 drop（旧序 prune 永不生效）；verify sibling 扫描改按文件名后缀判断（`extension()=="tar.gz"` 永假）。生产冻锁路径零改动；JS vendor 锁写入已随 scoped `js_foreign` 3/3 在本轮冻锁／离线检查下实跑，`@major` 消费已由 `module_identity_contract` 6/6 实跑覆盖（见包身份条目）；当时仍在途的 `#js` 锁定依赖运行期消费由下方终轮补记覆盖。中途 5+4 红为共享引导资产在途编辑（`evaluator.zio`/`expand.zio`），mtime 稳定后单次复跑全绿，非本轮回归。**ForeignImportGate 补记（2026-12-06）**：`package_manager_contract` 整轮 **40/40**（含 `js_foreign` 6/6，顶层正／负例均实跑）；module-header 场景仍被类型化拒绝、跟进修复在途；mutable 路径在该轮快照后未覆盖，不记验收。**终轮补记（2026-12-06，Main 核验）**：`package_manager_contract` **41/41**，含单段 `:as` 与真实模块头 `#js` 的执行用例、执行走 verified immutable snapshot——`#js` 锁定依赖运行期消费在该口径下实跑覆盖；40/40、37/37 轮按历史保留。
- **外语链（D6 互操作）**：`cargo test --locked -p zio-js --test dot_interop_macro_contract` 11/11；core `reader_dispatch` 26/26；fresh CLI 字面 `.` 的 quote/`macroexpand`、方法 `this`、能力撤销与 fmt 均实跑通过（计数为主代理核读切片回报）。**DotCompilerJoin 补记（2026-12-06）**：`cargo test --locked -p zio-js --test dot_interop_macro_contract --test dot_interop_compiled_contract` **19/19 + 6/6**；聚合 `cargo test -p zio-core --test contracts -- lisp2 shape keyword macro_defsite multi_arity letfn flet` **119/119**。隐式 `.method`／a.b.c 链不再列为主动缺口，兼容边界保留 real FFI target 支持；外语说明符 `require` 消费按包管理终轮补记口径（41/41 覆盖 `#js` 锁定依赖运行期消费）。ForeignImport 源码在较早窗口编译通过，默认 JS 行为的更广面未在该窗口单独复验，不记验收。**默认组装首次快照（2026-12-07，Main 核验）**：JS 侧 **8/8 + 66/66 + 38/38**、CLI **7/deny/span**——为默认组装的首次快照。**同轮定向（2026-12-07，Main 核验）**：JS fixed-key **69/69**、tag/reader **38/38** + 真实 CLI——编译重绑与 flet 修复后绿；`zio image save` 的 `%raw-block` 错独立。宿主启动成本（核实原始历史）：同 fresh debug binary 实测 **2.879／3.088／4.205s**；早前 **2.78／51.9／54.4s** 为不同构建（eager binary），不写同 binary 跨轮，53.9s 为首次 I/O 拒绝路径、不作稳定成功写耗时；lazy 源码已接、fresh 验收尚未。**ManagedForeignBlockJoin 补记（2026-12-07，Main 核验）**：`cargo test --locked -p zio-js` **70/70**、`default_assembly_contract` **12/12**——实际 compile→serialize→fresh JS register→deserialize/execute 7 例，仅能力位无 backend 时类型化拒绝；裸 wire 在目标会话重新编译（受 realm 缓存）。先前记录的 image-save `%raw-block` 与 host-vouched digest 预编译载荷条目分别保留。
- **相等三谓词（D3）**：EqualityIntegration 定向：首轮 D3 合同 9/10——唯一未过是 Meta 面对象 `defclass`（根因已定位），AST/VM 面真绿；同日复跑终值 **10/10 全绿**（末项 `eq_and_scalar_eq_see_object_identity` 通过，OBJECT_PROBE 三面 `(true false true false)`）。首轮期间 numerics 侧结果保持有效、未重做：`collection_keys` 6/6、`numeric_tower` 13/13、`numeric_boundary` 12/12；两文件三面 conformance 均绿；Rational JSON 独立合同通过。期间共享树 lib／compiler.zio 编译错属对端编辑中间态，随 SyntaxBaseline 落定自愈，未触碰他方源文件。
- **模块头 v1 合同（ModuleSyntax）**：`module_v1_contract` 18/18（AST 面与 VM 面两执行面一致；meta 面尚未带 v1 头，是 R-MOD-13 切片登记在案的剩余项）。覆盖：同包 `require` 与限定访问门、`:as` 不导裸名、`:refer` 双槽保真、导入冲突回滚（连同前缀一并回滚）、`:alias` 前缀冲突保留先登记者、`:rename` 解析被导出面、重复目标名类型化冲突、私有绑定在裸导入与限定门两处均拒绝、循环 require 为稳定类型化错误且失败安装已清理故重试命中同一拒绝、`m//` 成员名（`(export [/])` 下的 `m//` 与核心 `/` 并存）、`:exclude` 在 `:refer :all` 与显式列表两种选择形下均剔除、字面子句元数与枚举违规类型化解析错误、空 `require` 子句、遗留模块形状不变。**ModuleShape 实现在途**：模块形状实现的整轮测试尚未收口，本条 18/18 不代表模块实现面全量验收。**ModuleShape 补记**：`macro_defsite` 7/7；Shape 定向 10/12，其中 dolist 组合已绿。**ModuleReload 补记（2026-12-06）**：`module_v1_contract` 25/26——合同已按 ADR-087 直列向量写法实跑（`(require [pkg/base])`、`(reexport [pkg/base [run]])`），旧 18/18 轮依赖的外层 `[[...]]` 形状口径按历史快照保留；唯一失败 `shadow_gate_covers…` 是 defclass `symbol not found: forms` 编译病灶（裸生产脚本 `(defclass foo [] [])` 无模块亦可复现，非模块代码）。`module_reregister_contract` 5/5（ADR-087 D4.5：production 重注册在 body 前类型化拒绝且旧注册保留、嵌套定义拒绝、dev 替换保留旧别名、重复 require 走缓存无害、loader 文件模块豁免；`dev_module_reload` 默认 production，仅 REPL 显式开启）。`namespace_keyword_contract` 10/10。**终轮补记（2026-12-06，Main 核验）**：三窗口分别为 25/26（defclass `forms` 红）→ **26/26**（compiler slot 工厂修复）→ **27/27**（单段 alias 新增），两步修复不得混归单段；25/26 与旧 `[[...]]` 形状 18/18 轮按历史保留。**ConformanceBoundJoin 验收续记（2026-12-07，Main 核验）**：ImportedMacroJoin 模块稳定快照上 `cargo test --locked -p zio-core --test conformance_three_face_contract` **1/1**，含 10-modules 011–020；十条 slash 名拒绝已修并二次 verified，FACE_GAPS 现只含既存 continuation 文法面豁免、台账外分歧为 0——模块头 meta 面覆盖以该套用例为限（`install-scope` 与 reexport 依实际实现写落、未单验）；runner 此前机器实跑 8 并发、现才显式 cap 4，峰值 VmHWM 约 2.00GB、两次运行 24.3/24.7s（一次编译、同一二进制），此前 8 worker 7.05GB／8.0s 按历史；不同快照／并发，记录为实测、不做单因果推断。**DotCompilerJoin 终值（2026-12-07，history turn13 已核）**：`cargo test --locked -p zio-core --test macro_defsite_contract -- --test-threads=1` **9/9**（6.13s），覆盖 VM/AST 裸标记及公开 interpreter/env 私有操作拒绝、正常导入 =40；旧 7/9 的两条 `ffi/get` 红、8/9 的单条混淆门控均转历史。**QualifiedValueAliasJoin 补记（2026-12-07，Main 核验）**：两个书中 CLI 用例实测——正例 `[7 6 8]`、跨作用域拒绝成立；`module_v1` 复验受中间 compile 状态阻塞，不记复验。
- **AMOP（ADR-089）**：Ast+Vm 16、image 31、zos 31 通过；Meta 面修复确认：`cargo test -p zio-core --test contracts -- meta_interpreter docstring amop update_class type_hierarchy` 74/74，含 AMOP Meta 16/16（`defclass` 的 `cond`／`let*` 修复）——此前 Meta `items` 失败转历史记录；后续若有相关变更须复验。**Assembly protocol 状态（2026-12-07）**：P3 合并日志（`target/acceptance-logs/20261207T-syncgate/P3-merged.log`）实测 assembly **14/17**，此前汇报的历史 14/12 自相矛盾数字作废；其余见效应条目 P3 合并段。**P5 短门（2026-12-07，`P5-short.log`／`35-P5-short-gate.txt`，详见效应条目 P5 段）**：assembly **18/18**；版本混装 A/B 当前两条真实 probe 仍为开放缺口，18/18 不记为该缺口已解决。
- **Org 源块合同新一轮（OrgSyntaxAudit）**：`just test-org-syntax --nocapture`（即 `RUST_MIN_STACK=… cargo test --locked -p zio-cli --test org_syntax_contract -- --nocapture`）23/23、退出 0：111 个 `.org`、328 个 zio/lisp 源块，执行 278（stdout 253／stderr 25），skip 50（fragment 14／host 15／planned 21），违例文件 0。本轮修掉过时的复合调用头示例与站点相等示例，新增点调用头／quote 等 4 个 live 块。2026-12-05 终轮节的旧语料口径（321 块／执行 270／skip 51）按历史保留，不回写；`#js` 等外语说明符的可执行产物接入仍在途。**metadata 稳定合同新轮（2026-12-06，`org_syntax_contract::org_corpus_zio_blocks_carry_stable_test_metadata`）**：111 个 `.org`、346 个源块、执行 296（292 成功／4 失败，失败均为多步线程宏块）、分类 skip 50、结构违例 0；对照 scan2 的 13 失败，scan3 余 4 失败，合计 **9 个用例转绿**（6 个动态域 + 1 个内存流参数 + 2 个站点 map）。**终轮（2026-12-06，Main 核验日志 `oaj-final-gate5.log:165-191`）**：`just test-org-syntax --nocapture` exit 0、**23/23**：111 个 `.org`、346 块，执行 296 全部通过（stdout 265／stderr 31），skip 50（fragment 14／host 15／planned 21），违例文件 0；`org_corpus_zio_blocks_carry_stable_test_metadata` 与 libs Shape（`libs_token_loads_shape_cl_module_from_repo`）同轮绿。gate4 的 21/23 + 5 红与 metadata 轮 292/296 按历史保留；终轮口径下语料执行块全部通过。**OrgSnapshotAcceptance 快照归档（2026-12-07，Main 核验，日志 `oaj-snapshot-org-gate.log:21,28-88`）**：历史 runner 2026-12-06 21:52、现 CLI 02:39:41（CLI 新于语料快照）；111 个 `.org`、353 块、执行 304（stdout 271／stderr 33）、skip 49（fragment 14／host 16／planned 19）、结构违例 0；退出 101、**21/23**，corpus **14 红**（12 libs 超时 60s、2 stdout/诊断陈旧；另 standalone Shape libs timeout），231.75s。上一轮 296/296 终轮按历史不改。已交 2 项预期修正、性能定位中——根因未实测前不写确定结论。**后续（2026-12-07）**：两个 mismatch 已各单例修复，`#py` 新增用例逐例通过；整库仍为最新 **21/23** 快照。**当前快照终值（2026-12-07，`target/acceptance-logs/20261207T-syncgate/ORG-org-syntax.log` exit 0）**：`just test-org-syntax --nocapture` **23/23**——111 个 `.org`、357 块，执行 **315 全过**（stdout 280／stderr 35），skip **42**（fragment 14／host 17／planned 11），违例 0；针对当前快照。四册新增可执行例块已纳入本轮；计划块（planned 11）仍包含 `&state`、类 catch/finally 和网络/调度等未交付范围。`throw-to` 当前失败见 L6 **65/72**（assembly 3、throw 2、depth 1、fixture 1；同次 FunctionHint 已解除）。历史快照（296/296 终轮与 21/23 快照轮）不改。
- **词法 with-syntax 标签装配（TagAssemblySyntax，ADR-089 轨道A／ADR-090 §2.1）**：`cargo test -p zio-core --test contracts tag_assembly` 12/12（11 条原合同 + Main 审查要求的手写 `%raw-block` kind 校验）：生产 VM 入口（`bytecode::run_source`，与 CLI `run_script` 同入口）上的词法 `with-syntax` 标签装配——标签处理器是编译期求值的普通 Zio 函数、装配不执行，词法隔离、origin 溯源与严格 kind 诊断均实跑通过；并修两处真实缺陷：用户宏劫持保留头 `zio--syntax-frame`（`zc-special-op?` 经 `zc-special-ops` 在展开前拦截）、`expand_tag` 对 kind 错的手写尾给指向块 span 的类型化诊断；两条 fixture 自身不一致已修正。外语块跨会话授权验证另记 ADR-090 条目。
- **调度验收（SchedulingAcceptance）**：终轮 `reduction_preempt_contract` 9/9（首轮 8/8 按历史保留；新增冻结边界逐相位钉——pad 0/5/15 三相位 drift 实测 24/24/24 完全相等，旧 fire 下 9/10/19/29/38，判别力已实证；一次编译 + 每 program 独立 fresh ctx，整个合同 2.55s）；`pause_resume_contract` 10/10（含 pause capture flush 双扣修复：capture 落账从 `spend(fuel_block)` 改为 `spend(fuel_block - 1)` 只记已执行尾，修复前 paused+resumed 总账实测恰好 +1，钉 `vm::tests::pause_capture_flushes_the_executed_tail_only`）；lib fuel+pause 单元 4/4（首轮 3/3）；scheduler／future／task_cancellation 窄集 55/55。通过口径如实记：软时片仍是复制语义、不是无复制转移；相位 pad 是探针，合同注释注明 codegen 变化后需重新扫相位挑选。首轮口径（8/8、四过滤合计 65/65、fuel 3/3）按历史保留，不回写。
- **浏览器 SiteOrgVerification**：源码 SSR 渲染/导航 18 项通过、SICP live 块通过；equality live 块用旧 WASM 失败——两者分别记录，WASM 重新构建后再跑，不混记。2026-12-06 终轮口径：两个站点源码 SSR 浏览器验证与既有 WASM 检查范围保持分别记录，最终 tracked WASM 未重建。
- **镜像函数根（ImageRootCutover）**：`image save --root` 根查找所有权探针优先（两槽绑定名仍存该值）、无拥有时回退 own 函数槽（`get_fn_owned`），仅 prelude 名与未绑定名拒绝；`--kind app --entry NAME` 改为保存时类型化拒绝（缺名／宏／非函数值），legacy 值槽可调用根仍按 D1 前读取可保存。恢复侧三个 CLI 根绑定点（`image_lifecycle.rs` 运行、`commands.rs` 轻量运行、`main.rs run_app_image`）把可调用根绑进函数命名空间（`set_fn`）、值根绑值槽——复用 `save_zioge`→`save_named_image_with`+`restore_image`+`root_names`，未造第二保存通道；core 侧接线调用者（`bundle.rs:213`、`experiment.rs:584`、`harness.rs:906`）仍经 `set` 绑定，留给其所有者。真实 CLI 隔离沙箱验收：函数根保存（`root: greet -> node 0 (function)`）并运行 `--eval "(greet)"` → 42、应用类型入口调用 42；旧值根裸名求值 42；双槽名值胜出 5；未绑定拒绝对点名；函数根裸名 D1 类型化 `unbound variable: greet (greet names a function…)`。生产脚本语言作用域真原生 app smoke：`tools/build-site-zioge.sh` 针对 `apps/server/main.zio` 的精确保存行现为 `--kind app --entry main --root main`（函数根），`zio --app` 启动恢复该镜像、运行入口、发出 `p7b-server-listening` 并返回 HTTP 200。合同：`image_lifecycle_contract` 18/18、`bundle_contract` 12/12、`build_release_contract` 2/2、zio-core contracts image+zioge 64/64、harness 23/23；三个 CLI 合同的复合调用头按 VM 提示改为 `(funcall (get root-0 :bump))`。**L3 镜像冻结快照（2026-12-07，Main 核验，`target/acceptance-logs/20261207T-syncgate/L3-*.log`）**：对应测试二进制直接过滤 `image_contract::` **36/36**（同二进制过滤，非重复 Cargo）；精确复合调用头 **1/1**；essential 三组 **54/67**——6 缺 compiler helper、3 动态作用域配对、4 续体/fixture。镜像标签 5 项与本次按模块名的导出合同记终值；普通 Effect 子类镜像跨上下文仍未解决。
- **声明引导（DeclarationAcceptance，ADR-093 切片）**：fresh CLI 恢复（三处括号病灶逐 form 归属核实后修复：`declare.zio:288` 多一右括号、`compiler.zio:809` 向量收口与 792 行 `let*` 绑定向量缺 `]`，829 行原 5 个 `)` 正确保留；全文件严格配对扫描过才重编译生效）。declare pass 真 bug 修复：`analyze.zio` `zc-bindings` 并行 let 收尾只传 1 参致所有并行 let 全挂（WrongArgCount 2/1，含空绑定；已补传 `bindings`）、`declare.zio` 三处顺序依赖误写并行 let 改 `let*`、nil 值键 + `put` 组合改 `(or (get … nil) {})`、`zd-fail` 类别前缀剥冒号路由、`declare_contract` 登记 Cargo.toml。CLI 定向矩阵为**中间态 3/15**（不记验收）。已过：合法 `(declare (type Integer x))`（defun 向量+圆括号参数表、let 块首）、顶层 ftype 简写与 `(Fn () Integer :effects ())` 签名记录、let 绑定检查真行为（`TypeCheck expected Integer, got String`）、recur 合法循环原子提交（求和 6）。命名失败类目：A 声明检查点未触发——`decl-types` 在 `zd-apply`（put 在 `with-rest` 上）与 `entered` 循环所用状态间丢失，`zd-check-param` 收 `t=:none`，参数入口／全局定义／自由变量三查静默放行；B 闭合 `:effects` 门误伤编译器内部 desugar 调用（`>` 被报 unknown open effects，`perform_gating`/`closed_effects` 两测挂）；C `(recur "s")` 报 `TypeError` 而非 `TypeCheck`（span 正确，疑 `zd-recur-commit` check-type 常量／槽装配）；D 共享 blocker：`let*` 同名重绑定在实参位置报 "not a function: integer 2"（裸 let*、声明位置、尾位置均正常；let 核心机制所有者区域，已转交）。**DeclareChecks 后续（同日）**：A／B／C 三类根因修复落地（6 处 wrap 位点 declare 前置 + `zd-require-body`、loader `run_forms` 逐 source unit declare prepass、`zd-check-free` 入口断言与绑定指令化 `zd-emit-check`、效果门改 21 键编译器可证纯原语白名单（白名单 ∧ 未遮蔽 ∧ `describe-symbol :native` 三重身份证明，高阶 native 不豁免）、`zd-loop-types` form/datum 归一、`zd-export-names` recur 元数修复），`cargo test -p zio-core --test declare_contract` 终值 **13 通过／4 失败（共 17）**；剩余 4 失败（ftype 位置纪律 ×2、模块内 SymbolNotFound ×2）溯源并发在途编辑（compiler.zio declare 提取路径被覆盖、全局解析提前拒绝），非 declare.zio 语义；前述 3/15 中间态按历史快照保留。**终轮补记（2026-12-06，Main 核验）**：`declare_contract` **16/16**，登记验收；3/15 中间态与 13/4 轮按历史保留。
- **层语法与动态域（LayerSyntax，ADR-089）**：`cargo test -p zio-core --test contracts layer_contract::` **21/21**，合同重写为 ADR-089 草案官方形状（`(defmethod gf qualifier? (specs…) :in LayerName body…)`，`docs/design/drafts/adr-089-zos-amop-assembly.org:43`）。三处根因修复：`install_method` 此前在特化列表前解析 `:in` 且不推进索引、层方法落基础表（触发 ambiguous applicable methods）；`deflayer`／`with-layers`／`without-layers` 缺 `zc-special-ops` 编译器条目；引擎侧链增量改为 `DynFrame::Layer` 携带 `LayerFrame`（`active_layers` 优先读 VM 动态帧链，恢复／暂停／取消／展开走既有机制）。fresh CLI 探针输出与合同逐字一致。**口径**：在途全量 `--test contracts` 1306/20 是并发对等编辑下的移动快照，不是绿门；perf 与 delimited target outer/Fiber 仍另行评审。**RootLayerAcceptance 补记（2026-12-07，Main 核验）**：exact `cargo test --locked -p zio-core --test contracts -- a_slice_resumed_under_b_sees_b_plus_c a_barrier_in_the_slice_masks_the_target_chain_and_restores_it` **2/2**（0.61s）——强化版 capture 时屏障已活跃、恢复范围正确。同口径 `--lib root_consult_contract` 0 tests ran（`vm/wire.rs` cfg(test) 两处 fixture/类型阻塞），保持未验；span col 是强化断言期望、非已观测。
- **包身份（PackageIdentity，ADR-087 D4）**：`cargo test -p zio-core --test module_identity_graph` **8/8**、`cargo test -p zio-cli --test module_identity_contract`（真实 CLI + 临时 fixture）**6/6**：`self/` 相对解析与裸脚本 typed refusal、包根逃逸拒绝、双 major 共存且未加版本拼写类型化拒绝、每 identity 跨进程与重 require 恰一次加载、未声明依赖拒绝（"granted roots are not authorization"）；手动探针 `vendor/http/client` 与 `client@2` 均 green——`@major` 消费路径已在该 6/6 实跑覆盖。**源码状态（区别于验证）**：`langs/core/src/bootstrap.rs` `language_context_full` 现于装配包图后在顶层上下文安装 `profile.path_loader()`——前次会话该修复从未落盘，此前全靠平坦授权根下的旧名加载器兜底；另补 fixture `config.zio`。**PackageGraphFixtureJoin 补记（2026-12-07，独立定向结果，Main 核验）**：`module_identity_graph` 复跑 **8/8**，新增 `PackageGraph.foreign` 的 test fixture。
- **效应 as-run 计数（主代理核读切片回报）**：`effect_contract::` **81/81**（stable `&else` 面）、`multiple_values_contract` 29、`control_transfer_contract` 9。`&once` 端到端落地（`Continuation.once_gate` 在两个恢复入口收敛点消费，先于提交、拒绝不消费，位置在 barrier/extent 检查之后；别名 `#'resume` 经 funcall 恢复探针出自较早的 EffectKernelJoin 轮）。实例身份切片落地（EffectIdentityJoin，ADR-088 §2）：内核 `Effect`/`Condition`/`Error` 根类与按 cell 身份注册表（只读根重定义事务性拒绝）、`(make-effect [name])` 实例标签、`perform` 与 `handles-effect?` 共用一条统一选择路径（内层 Prompt 优先、类子句 CPL 按书写序、Prompt 内 `&else`）——`effect_identity_contract` 真实 smoke 窗口 **10/22**，12 红全部溯源他人 in-flight（defclass `forms` 病灶、expand.zio parse error），引擎分派面已逐项探针实证（类子句收实例、标签按身份匹配、`invalid-effect-id`、重复类选择器拒绝）。**浅恢复补记（2026-12-06，DotCompilerJoin／Main 核验）**：定向合同 `shallow_resume_grafts_the_resume_call_point_evidence_root`（语法面）与 `shallow_resume_graft_survives_the_first_class_face`（一等面）均通过——`&shallow` 嵌套已绿的两种路径（语法面／一等面，§3.1 嵌套例 `(:inner 42)`，内联写法亦通过）；聚合 `effect/handler/graft/layer/extent/condition/decline` 过滤单轮 **238 通过／3 失败**（独立观察，非绿门；历史聚合保持原样、不改写为通过），三红为 effect_identity 两条与 vm_condition Meta 一条，三条均有后续定向证据、最终统一聚合尚未运行。**MetaRestartRegression 验收（2026-12-07，Main 核验）**：`cargo test -p zio-core --test contracts vm_condition` **10/10**，含 all executors 的 map callback restart 案例；`meta_interpreter` **18/18**、`condition_restart` **21/21** 同修复——用户可见口径：Meta 回调此前未能在原动态范围找到 handler/restart，修复后可以找到；聚合 238/3 中的 vm_condition Meta 红转历史。**KernelRootLifetime 验收（2026-12-07，Main 核验）**：exact 聚合 `heap_lifecycle_contract lisp2_pure_contract effect_identity_contract` **50/50**（见 Lisp-2 条目），聚合 238/3 中的两条 effect_identity 红据此转历史。实现细节（原 ADR-088 草案 §3.1 证据段迁入）：`EndEffectHandler` 开帧配对当前以 owner 深度配对 + 派发活跃为准（`remove` 单帧、不截断），Return/TailCall 同读最内非 grafted 帧——该细节随代码仍在演化（root-prompt marker／S1 豁免刚落地，Tier-0-elided root resume 未落），以源码与合同为准，本条不钉死。**EffectRuntimeGate 探针口径（2026-12-07，Main 核验）**：早期探针覆盖 root plain／extent 与 cleanup once／unmatched typed；底层 per-frame marker／current span 接线已在源码（源码状态）；最新 `root_consult_contract` 值／错误／原始 span 强化后，history turns 10–11 明确仅有编译失败、lib 侧 0 tests ran（`vm/wire.rs` cfg(test) fixture/类型阻塞）——不写强化版已绿，span col 是强化断言期望、非已观测；两个 Layer 例后经 RootLayerAcceptance exact 实测 **2/2**（capture 时屏障活跃、恢复范围正确，见层语法条目）。**ConditionDeliveryJoin 快照（归档）**：**21/21**、聚合 **182/182**，为 hollow abortive 句柄重构前快照。**标准条件证据（2026-12-07，Main 核验）**：真实 CLI 构造／继承 Condition fields 与 `DivisionByZero` class 通过；真实 CLI bound fields／`DivisionByZero` class 与原生 division 的标准条件转换尚未完成——`(/ 1 0)` 仍为 EvalError、未走 `DivisionByZero` condition；聚合 **178/3** 按实测记录、不当完整门。语料新增用例仅逐块通过，整库门待统一 Org；根回退、标签、`&state`、恢复在未检查前不更新。**typed condition delivery 终值（2026-12-07，Main 核验）**：同轮两定向 **22/22 + 234/234**（条件实例／普通 perform／终止清理）；`effect_identity` **24/24**、`heap_lifecycle` **14/14**（`make-effect` 铸造标记，与 `Effect` 根直接实例区分）。同次四过滤 **63/17 不是绿门**——17 红全在 effect_state 20 条内，不称手册状态例已过。**续体与 assembly 观察**：续体 **8/13**（5 待修）；assembly 历史 14/12 自相矛盾数字作废，实测见下方 P3 合并段。仍未验收：`&shallow` 独立 Layer 浅卸载、`&state`、`resume-with`/`throw-to`。**P3 合并实测（2026-12-07，`target/acceptance-logs/20261207T-syncgate/P3-merged.log`、`33-P3-grouping-corrected.txt`）**：五过滤合计 **67/92**——assembly **14/17**、`effect_identity` **28/29**（唯一红为新增 test parallel let 用例，修后未验、不记通过）、`effect_state` **3/20**（17 红：8 syntax node 取名、9 integer-index）、`resume_delivery` **10/14**、`tag_assembly` **12/12**。Return 查找缩到 dyn_base 以上仍不能消除普通 with-handler 的外层 Layer 反例，不能称关闭。宿主旧 debug CLI 对照：P1 裸 open/write/close 绿、无用户 handler 的 with-file 红、加词法转发的缩小 P3 绿、MemoryStream P4 无落盘；完整 forwarding fixture 仍此前红。同 agent 未完成修补不计通过。**P5 短门实测（2026-12-07，`target/acceptance-logs/20261207T-syncgate/P5-short.log`、`35-P5-short-gate.txt`）**：合计 **84/100**——assembly **18/18**、`tag_assembly` 12/12、`dynscope` 5/5、`effect_identity` **29/29**、malformed 1/1、`effect_state` **6/20**、`resume_delivery` **13/15**；另 1 known-loop 本轮未执行。旧 throw **2/2**，新 2 例在 fixture 层挡住、matched branch 待验；`&result` inline 真值 `(70 7)` 旧 Debug 断言失败。版本混装 A/B 当前两条真实 probe 为开放缺口——assembly 18/18 不记为该缺口已解决。
- **Org 覆盖（OrgCoverage）**：290 个可执行候选／skip 51；整轮 `just test-org-syntax` 23/23 **只对应早前语料**，本轮扩展示例为逐例单独验证，两者不混记；fixture 改为显式 require 别名与 export。未决收窄：Compile-time Shape／dolist 中 dolist 组合已绿（Shape 定向 10/12 内，见模块头条目补记），余 Compile-time Shape。整库语料此后已由 `org_corpus_zio_blocks_carry_stable_test_metadata` 复跑（2026-12-06：metadata 轮 292/296，终轮 296/296 全过、23/23，见上方 Org 源块条目），本条 290／51 为该轮之前的历史口径。
- **with-open／纯流独占（IOSyntax，ADR-091）**：逐例 fresh CLI（`--lib-dir libs`）实测与合同期望一致：独占拒绝恰关一次（closes==1，拒绝在 extent 内 body 前）、装饰链独占透传（包装未洗掉所有权）、`:reentry :allow` 重入（closes==1、已关闭流自拒）、外层 call-cc 中止清理、默认 deny 释放后重入报 `continuation-reentered-released-resource`。历史整轮：`io_stream_contract` **10/14**（4 失败根因修复于磁盘后未复验）、IOExtentJoin `--test-threads=1` **13 通过／1 失败**（`buffer->string` 错 refer，修复后仅定向两项目通过、未再整轮）——均按历史保留；同轮 `extent_contract::` **21/21**。**源码状态**：`libs/zio/io.zio` `exclusive-resource?` 改按类身份 `is-a`、独占性沿 `:inner` 槽名义透传（不重声明 `:inner` 的装饰子类不透传）。原「最终 Org 整轮未绿」开放项已由 2026-12-06 终轮 `just test-org-syntax` 23/23、296/296 全过核销。**HostStreamVerifyJoin 验收续记（2026-12-07，Main 核验）**：`cargo test --locked -p zio-core --test host_io_contract` 最新 **9/9**（此前 7/7 轮按历史）——真实 bridge mint、跨 context 拒绝、drop 后提交，缺库 vs 缺传递依赖已区分；CLI denial／intercept 通过；forward 仍 `return with an unclosed dynamic scope` + released-resource 清理拒绝，含真实 host 根咨询；真实 CLI `cargo test --locked -p zio-cli --test io_stream_contract -- --include-ignored` **17 通过／4 失败**——拦截通过，两个 fixture 括号错误在修，往返与一次清理为真 scope/extent 运行时红。口径：宿主接线与隔离已验证，不再概括为「root handler 无实现」；端到端仍不全绿，`io_stream_contract` 全绿待修后整轮。
- **HOF 制品（HofArtifact）**：稳定窗口实跑 `cargo test -p zio-core --test self_hosting the_embedded_hof_artifact` **1/1**、`stdlib_contract::map_` **3/3**、`effect_contract::perform_inside` **5/5**；`hof.zio` 回到真实旧 ABI（`map` `[f coll & colls]`、`core--hof-seq` 经 `check-type` 走同一可捕获 `type-error` 类别、`mapcar` 记录为转发别名）；`hof.wire.json` 重生成为修复后源码 CLI 来源编译 22,995 字节。**移动快照**：此后前端变更（`engine.rs` `else_clause`）已落地，wire 将再漂移，重生留待下次分配；`(map f "xy")`／`(map f)` stdin 拒绝端到端因在途 ABI 中断未验证，现有合同未钉这些路径。Main 定点复验在另一窗口 canonical embedded HOF 编译仍 **1/1**，与首轮分别记账、不合并计数。
- paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530`：本会话 `o2ctl mcp list` 仅 magpie 一个连接器、无 paca 接口，沿用未同步口径。
- **Lisp-2 D1 定向门（Lisp2BaselineGate）**：contracts 定向过滤 **19/19**（`lisp2_pure_contract` 全部、`lambda_list_lazy_initform_contract` 全部、`toolchain_contract::rest_higher_order_and_closures`、`cl_native_contract` lambda 各门；1342 例过滤）；fresh CLI smoke 此前在 defclass 处报 `Error: symbol not found: forms at line 22, col 1`（与 EffectIdentityJoin 定位的 `zc-slot-predicates` 在途病灶同因），后续分段续跑：defclass 之后单独观测到 `protocol-cpl: generic`，Refusal／Where 等用例通过；完整定点（fixed point）未完成，临时日志已删除，证据以本条与合同／用例名为准。较早 SyntaxBaseline 的完整 smoke 按历史快照保留，不混记。**KernelRootLifetime exact（2026-12-07，Main 核验）**：`cargo test --locked -p zio-core --test contracts -- heap_lifecycle_contract lisp2_pure_contract effect_identity_contract` **50/50**（此前 heap+lisp2 过滤 26+1 轮按历史），两并存 ctx 与旧 heap 0 残留已验；镜像（image restore）侧仍无 ClassIdentity 恢复路径（前后一致），不据此写整个内核根生命周期语义已通过；近会话 TLS 问题相关测试不得放宽、也不得记为设计允许。
- **命名空间关键字书侧（KeywordOrgJoin）**：`docs/book` 两章例块定向复验（私有 fresh CLI，与语料门同源 stdin 方式）：正例 `[:app/json/ok [:app/json/ok] 1 2]` exit 0 逐行一致，负例顶层裸 `::ready` stderr 含 `namespace keyword ::ready outside a module`、exit 1。整库 org 语料门已在 2026-12-06 终轮重跑（`just test-org-syntax` 23/23、296/296 通过，见上方 Org 源块条目）。
- **前奏作用域（PreludeSyntaxJoin／PreludeScopeReview）**：prelude scope 改动源码已在工作树落盘；**2026-12-06 终轮（Main 核验）**：`prelude_scope_contract` 实跑 **18/18**，登记验收。

## P6 窄门初验与 pass-2（2026-12-07）

本节只记当轮实跑与已观察事实；均为定向窄门，不是全量门，**终轮（Rust 整组复验、Org 重跑、WASM）尚未进行**，待 Main 放行后另起日志路径。日志根 `target/acceptance-logs/20261207T-syncgate/`：

- **初验 pass 1**（cutoff `main@fcde92e`，脏树 329 文件，本轮源码未改）：fresh `cargo test --locked -p zio-core --test contracts --no-run` exit 0，快照 `P6-snapshot-contracts-binary`（sha256 `ebf8bfeb…`）；`run-group.sh` 逐组独立进程（`RUST_MIN_STACK=134217728`、`--test-threads=1`、进程级 timeout），逐组退出码与失败名单见 `48-P6-gate-baseline.txt`。全绿 12 组：effect_identity 29、resume_delivery 16、assembly 34、tag_assembly 12、condition_delivery 22、meta_condition 5、vm_condition 10、with_handler_dynscope 5、multiple_values 30、scheduler 35、control_transfer 9、extent 21；窄过滤另绿 6 条。红组：effect_state 26/2、try_catch_category 3/1、control_macros 0/1、effect 90/1、local_syntax 8/13（组内 21 例）、layer 24/1、toolchain 窄过滤 0/1。旧 P6A2 known-loop timeout 已闭环（resume_delivery 整组 16/16），无需再单跑。
- **pass 2**（三处 fixture 修复落地后 fresh 重建；快照 `P6-snapshot2-contracts-binary`，sha256 `ef8d759f…`；`run-group2.sh` 实录 head=`fcde92e`、dirty_count=329）：`effect_contract::` **91/0**、`layer_contract::` **25/0**、`cl_compat_contract::` 整组 exit 0；`toolchain_contract::` 整组 28/2，新增两条合同期望漂移（`49-P6-pass2-incremental.txt`）：`try_catch_and_finally` 的 `multiple-value-list` 期望误写 Vector、实测 List（spec R-CALL-09，两面 `Value::from_spine`）；`runtime_errors_preserve_payload_and_location` 的 `(1 2)` 期望旧 NotFunction、实测 ADR-087 D1 类型化 `InvalidForm`（compound call head；`(funcall 1)` 的 NotFunction 路径实测保留）。均非 VM 缺陷，EffectContractAlignment 已修复落盘，**整组复验尚未跑**。
- **Org 门基线 336**：`just test-org-syntax --nocapture` exit 0，23/23；111 个 `.org`、377 个源块、待执行 336（stdout 293／stderr 43）、skip 41（fragment 14／host 19／planned 8）、违例文件 0（`P6-org-baseline/`）。第 3 章 §3.2.4 两个 skip planned 块（ADR-088 `&state` 分支隔离、`&shallow`/`&once`）经 fresh CLI 原样 stdin 实跑复核，输出与 skip 理由一致，skip 成立（48 号日志 §五）。站点模块 Org 工单在途，终轮需重跑。
- fresh CLI 分块佐证（`target/debug/zio-cli` 15:16Z，sha256 `e2c203d5…`：funcall `#'note` 对照、layer fixture 括号、§3.2.4 skip 块等）只作定向行为对照，**不记为本轮 Rust 全绿**。
- 旁证门：`cargo test --locked -p zio-core --lib vm::wire` 3 例 1 过 2 红（probe 表未随多值/层变体扩展的账债，非 wire 形状缺陷，48 号日志 §九）；最小 self_hosting 非 ignored 3/3 exit 0（§七）。
- paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530` 本会话无可用接口，沿未同步口径。

## P6 终轮实跑（2026-12-08，两轮分开列）

runner：`target/acceptance-logs/20261207T-syncgate/run-p6-final.sh`（轮 1）与
`run-round2.sh`（轮 2）；全部计数由脚本汇总 `.exit` 文件得出，日志根
`target/acceptance-logs/20261208T-final/`（轮 1）与 `20261208T-round2/`（轮 2）。

**轮 1**（冻结窗口 04:52Z，源码散列 before=build=after `331d9c22…`，构建期不变）：
28 组 F 合同全部 exit 0、**614 passed / 0 failed**（逐组：31、91、30、25、17、18、
6、14、9、31、43、14、21、34、16、25、27、5、1、29、5、10、5、30、35、9、21、12）；
G01 class_catch 8/0、G02 conformance 1/0、G03 host_io 9/0、G04 module_reregister 5/0、
G05 io_stream **18/0 + 3 ignored**（live-root io 用例只记录、不在主门强开；全组 482s）；
L01 vm::wire 4/0、L02 self_hosting 3/0（+2 ignored 慢档）；W01 wasm 绿
（artifact `f65d47ae…`，node 身份断言 + package-contract 1/1 + build-info 10/10）。
**O01 Org 红（唯一红）**：22/23，corpus 测试红于 v01:168 与 ch3:215 两块——
multi-shot 第二分支完成值被包成列表（`(43 44)`），最小复现 probeF/E/G，根因在
VM 交付层，非文档不符。轮 1 **不标整窗绿**：窗口 INVALID，增量恰为
`wasm.rs` 的 cfg(wasm)-only 两字段修复（`metaclass`/`shared` + `persistent_id`，
debug 聚合不可见，仅 wasm 构建暴露）。

**轮 2**（decline-token 补丁落地后二次冻结，散列 before=after
`48595e65…`，**窗口 VALID**）：直接受影响过滤面 R01–R10 全绿 —— effect 91、
effect_state 31、multiple_values 30、continuation_barrier 17、
condition_delivery 25、with_handler_dynscope 5、resume_delivery 16、
effect_identity 29（**Rust 合计 255 / 0**）；io_stream 收窄到两个直接 caller
（`native_cli_handler_intercepts_fsopen_with_memory_stream`、
`with_open_closes_once_on_normal_exit_error_and_outer_abort`）一次过滤 2/0
（105s，全组不排关键路径，18/0+3 ignored 沿轮 1 证据）；host_io 9/0。
**Org 23/23**（corpus：111 个 `.org`、378 个源块、待执行 **344**（stdout 298／
stderr 46）、skip **34** 条 {fragment 12, host 18, **剩 4 条 planned skip**}、
违例文件 0）；L01 vm::wire 4/0；L02 self_hosting 3/0（runner 快照步骤漏建该
binary，已按同散列单独补跑并入 supplement，其余组未重跑）。**wasm 增量重建**
同工具链绿：新 artifact `a8f4b8ca…`，三关（身份断言、package-contract 1/1、
build-info 10/10）全过。

**4 条 planned skip 仍在**（真实语料，非本两轮引入）：① `&once` 跨闭包恢复链
（ch3:314 一等 handler 下嵌套 fn/with-handler 闭包内 `resume` 未按合同交付——
实测第 3 次 `:yield 'c` 未交付、`&result` 收到 nil 而非主体值 `:end`；原
invalid-form 症状已不复现）；② TCP/TLS 网络面（ADR-091 目标态）；③
ParkEffect 调度交接与 Assembly 热替换（ADR-088/089/091 目标态）；④ 弱引用
API（`make-weak-ref`/`weak-ref-get`，设计示意、原语未提供）。新晋升 `&state`
块原样 stdout `((10 20) 2)` 实跑通过。with-open :804 期望为 substring 匹配，
以 runner 行为为准。release 固定点与工作区全量门不在本两轮范围（self_hosting
慢档 2 条 ignored 亦未覆盖）；VM 待补还包括普通 `funcall #'perform` 子句中止
返回目前可回流到请求点（复验在途，不阻塞本记录）。

**合计口径：Rust 255 + Org 23 + vm::wire 4 + self_hosting 3 = 285 passed / 0 failed**；
R01–R10+Org 的子集合计为 278（不含 wire/self_hosting）。站点终验已在最终
WASM `a8f4b8ca…` 上完成：模块语法／模块教程／相等谓词三页、交叉导航、空
console，Node live 4/4。终态两探针确认 `&once` 原样与旧差异相同；普通
`funcall #'perform` 子句中止仍返回 `(:wrong :clause-value)`（待补面，
复验在途）。

## 仓库瘦身、语法审计与产物分层（2026-12-08）

**文档与脚本**：`docs/blog/` 移除，仅把首版取舍迁入 `docs/design/language-rationale.org`；删除重复总纲 `docs/book/v01-syntax-and-features.org`、过期站点迁移脚本与无引用工具脚本（`tools/test-report.mjs`、`release-check.sh`、`build-wasi.sh`、`smoke-self-build.sh`）。`docs/plan/README.md` 现列三份活文档与七份参考文档；全仓 `docs/blog`/`v01-syntax` 引用清零，文档相对链接检查 0 缺失。

**语法审计**：新增 [`syntax-audit.md`](syntax-audit.md)，以 `special/mod.rs` 分发表为权威镜像，逐项对照 63 个特殊形式、reader 形式、模块头与宏层形式；修正 `status.md` 的 67 计数（生成器误计 4 个非注册 match 臂）与 07 章旧基数，收窄 `with-lock`/`with-transaction` 的「当前可用」误标。手册收敛为速查 + 语言参考两层。

**代码整洁**：`cargo fmt --all` 后 `just fmt-check` 通过；`just lint` 通过（清除全部 unused/dead-code/private-interface/clippy 诊断，未新增 crate 级 allow；两处 `mutable_key_type` 仅对惰性 keyword/身份键做局部 justification）。`just check` 259/259 通过。

**行为合同**：改动 crate（core/cli/host/js/mcp/lsp）全量 `cargo test` 通过；`just test-org-syntax` 23/23；`just test-lsp` 全部 language-service 检查通过；`just test-mcp` 11/11；`just test-wasm` 重建并通过引擎身份合同；`tools/project-status.sh --check` 通过；`apps/site` 构建通过。镜像入口补齐 keyword/rational/complex/set 根值（`image_lifecycle_contract` 18/18）。

**产物分层**：核心 `v*` 归档只含 `bin/zio` 与标准 share 树；`zio-lsp` / `zio-mcp` 由同一个 `.github/workflows/release.yml` 的组件轴（`core`/`lsp`/`mcp`）在 `lsp-v*`/`mcp-v*` 独立发布，npm `@lszio/zio` 不再发布 `zio-lsp` shim。`tools/package.sh lsp -o <dir>` 实测 staged 产物只有 `bin/zio-lsp` + `manifest.json`，且探针通过；`mcp` 仍按 Rust 组件 staging。`docs/plan/platforms.md` 给出 native/browser/WASI/ESP32 目标矩阵与 ESP32 编译门；`.cargo/config.toml`、`portable-atomic` 与 stacker cfg 已就位（本机未装 ESP32 工具链，未实跑交叉编译）。

**工具自举**：`zio-lsp` 已改为 Zio 自身构建。新增 `read-stdin-bytes`、`write-stdout`、`format-source` 内置，并以既有 `read-syntax` 的 span 数据实现 [`apps/lsp/main.zio`](../../apps/lsp/main.zio)；`tools/package.sh lsp -o <dir>` 先用 bootstrap `zio` 编译 `.zioc` 再 `zio build` 成单文件，并装配 `bin/zio-lsp` + `manifest.json`。staged release 产物逐项通过 `tools/lsp_probe.py`（initialize/utf-16、symbols、definition、references、diagnostics、不执行文档、formatting、shutdown/exit 0）。`zio-mcp` 仍是 Rust bootstrap：harness 的 compile/diagnostics、Budgets、CapabilitySet 与受限 runner 没有语言内置，MCP 探针无法在不削弱断言的前提下通过，详见 [`tooling-selfhost.md`](tooling-selfhost.md)。

**构建与打包分离**：`tools/build.sh <core|lsp|mcp>` 只负责编译与产物定位（`-o` 可选，默认 `target/<triple>/<profile>/<crate>`），`tools/package.sh <core|lsp|mcp> -o DIR` 负责把恰好一个二进制装配成发行树并写 `manifest.json`；原先混在一起的单脚本安装入口与组件环境变量选择一并删除。验证入口收敛为 `just check`（快速门）、`just test`（全量回归）与 `just verify <profile>`（`check`/`ci`/`wasm`/`release`/`selfhost`，产出单份 `target/reports/latest.{md,json}`）。发行侧由单个 `.github/workflows/release.yml` 覆盖 `core`/`lsp`/`mcp` 三个组件轴，工具发布不再单独成流。

**精简验证**：`just verify ci` 实跑 7 pass / 0 fail / 1 skip（tensor 无 torch），2308 tests；`just check` 259/259。`tools/package.sh` 对 core/lsp/mcp 的 debug 与 release 装配均生成预期树与 `manifest.json`，release 的 LSP/MCP 探针通过；`tools/build.sh` 的 `-o`、`--profile`、`--target` 与 LSP 自举路径均已实跑。四个 workflow 通过唯一键 YAML 解析，项目状态 `--check` 通过。

**发行打包**：打包适配迁至 [`contribs/packaging/`](../../contribs/packaging)，不保留别名；Homebrew、Guix、pacman 与 nfpm（`.deb`/`.rpm`）模板同址维护，`zio-lsp`/`zio-mcp` 仍走各自独立发布。发行归档统一命名 `<component>-<version>-<target>.<ext>`（`component` 为 `zio`/`zio-lsp`/`zio-mcp`，`version` 为去掉前导 `v` 的 tag，目标为 Rust triple，Unix 用 `tar.gz`、Windows 用 `zip`），校验文件为 `<archive>.sha256`，解压顶层目录即归档基名。模板只在 release 渲染阶段填入版本与校验值，带占位符的模板不得随发行发布。本轮实跑：`package.sh` 按新命名生成 core 与 `zio-lsp`/`zio-mcp` 的树与 manifest；渲染后的 `zio.rb`/`PKGBUILD`/`zio.scm` 无占位符，`makepkg --printsrcinfo`、`bash -n`、Guile reader 与 npm 包合同均通过；下载页过滤已接受 `zio-<version>-<target>` 且排除工具归档。

**版本基线**：全仓版本重置为 `0.0.1`，`tools/bump-version.sh --check` 纳入 `check`/`ci`/`release` 门禁；普通 MR 禁止改版本，只有 release MR 可用 bump 脚本同步全部副本，并须更新 CHANGELOG、重建 WASM、通过 `just version-check` 与 `just verify release`。

## 语法帮助表、reader 热路径与 ESP32 QEMU（2026-12-09）

**语法帮助表清零**：`documentation`、`set-documentation`、`update-class`、
`deflayer`、`with-layers`、`without-layers`、`defassembly`、
`zio--assembly-frame` 八个机制面补入 `SPECIAL_FORMS`；`HELP_TABLE_WHITELIST`
清空并由 `the_help_table_gap_list_is_empty` 钉住。63 个注册臂与帮助表同集。
实跑：`core_special_forms` 7/7、`query_contract` 28/28，新增真实
`describe-symbol`/`help`/`apropos` 路径合同；`just test-org-syntax` 23/23；
`tools/project-status.sh --check` 通过。

**reader 热路径**：`line_starts` 从每个递归 `read_from_tokens` 重新扫描改为
每个顶层程序计算一次并沿递归传递；`span_of` 使用同一份切片。reader 单元
32/32、reader/lexer/span 定向合同 41/41 通过。同机 pin 核、各 10 样本的
`vm_compile` 对照：`sum_loop_unit` 6.764→6.640 ms（约 −1.9%），
`recursion_unit` 21.908→21.311 ms（约 −2.7%）；主机有并发负载，不宣称
更大倍率。

**ESP32 QEMU**：新增 [`contribs/platforms/esp32`](../../contribs/platforms/esp32)，用 ESP-IDF 5.5、
nightly `rust-src`、riscv32-esp-elf 16.2 构建，QEMU `esp32c3` 实跑输出
`ZIO-ESP32 boot` / `3` / `ZIO-ESP32 result: nil` / `ZIO-ESP32 ok`。完整
`language_context` 在 C3 约 198 KiB 堆上分配 196,608 字节失败，故固件用
`EvalContext` + 核心 builtins 的最小 AST 面；求值放独立 32 KiB 栈任务。
这是仿真证据，不是实板支持声明。`tar` 在 espidf 上 target-gate（其
`filetime` 依赖需要 newlib 没有的 `utimensat`）。

## 单 VM 统一效应内核与性能对照（2026-12-10）

**单 VM 生产面**：AST/meta eval/load/Where reentry 已移除；host 候选路径与
生产路径同一 VM。生产 prelude 可调用函数全部改用预编译字节码。

**动态清理统一到 Extent**：try/catch、with-handlers、restart-case、
unwind-protect、dynamic-wind 现共用一条 DynFrame 链；由非当前 activation 持有的
陈旧 Catch/RestartCase 帧直接弹出，不再转移。

**eval_datum 不再持有 SourceMap 锁，也不再每次调用复制文件**；仅剩的一处按需
源克隆只用于 macro-defining／syntax-frame／positioned-diagnostic 编译单元。

**测试替换**：原先误导性的 spanless 分配测试改为 source-backed origin eval 回归测试。

**证据**：`just check` 单元 269 通过，core contracts 1540 通过，Org 23/23，
host isolation 5/5，CLI 22/22，zio-js 21/21，lint 0 warnings。

**一致性与性能对照**：native 与 WASM 执行同一 `fixture.zioc`，
sha256 `877cd41e9bfd82aef3bba58743bebdc2c323cf176533d51d0e5f0088b4a31679`，
stdout 逐字节一致。配对隔离 HEAD vs worktree，预编译热 VM 中位数：
sum_loop_unit 0.44x、stateless resume 0.55x、stateless decline 1.26x；
冷启动 trivial CLI 脚本 +8.5%，`--version` 无变化。结果为标注 host 噪声的
对照，测试产物存 /tmp，未保留。

**两处性能项复核（2026-12-10）**：

stateless decline 回归不成立。基线 `02cf2f0` 与 `3e3e5f7` 各自隔离构建、
同一 bench harness、`taskset` 固定单核、3 轮 BASE/HEAD 交替：预热后 0/3 轮
HEAD 更慢，r2、r3 HEAD 更快（5.05 ms vs 10.39 ms；4.96 ms vs 5.36 ms）；
同一基线二进制三轮 decline 中位数 6.43 → 10.39 → 5.36 ms（1.94x），先前的
1.26x 落在二进制自身波动之内。`vm/engine.rs` 未改动。

trivial-script 冷启动回归成立并已修：`prelude_artifact::install` 不再每进程
用 Rust reader 重新解析 52 KB 内嵌 `core.zio` 生成 span 表（占 16.5 ms 安装
的 7.2 ms），改为注册源码 + 标记 stdlib + 预置空 span 表（fail-closed，
FIX-LIB-2 本就要求 stdlib 帧不占 span）；`remap_span_sources` 改为移动常量
分配而非深拷贝 ~18k 常量。40 样本冷进程配对、bootstrap CI：trivial 脚本
+5.93 ms（CI [+4.72,+7.35]）→ +4.17 ms（CI [+3.19,+4.94]）；单 prelude 调用
+7.33 ms（CI [+6.59,+7.62]）→ +4.19 ms（CI [+3.54,+4.68]）。run 阶段
（读 + 编译 + VM）两版一致（0.6 ms vs 0.5 ms），增量全在 pre-run。

**未解决**：残余 +4.2 ms 冷启动增量来自预编译 prelude 本身的设计成本
（serde_json 解析 3.7 ms、`from_wire` 1.9 ms、VM run 2.5 ms、
`run_artifact_in` 克隆 0.5 ms），需改 wire 格式与 `vm/types.rs`、
`vm/frontend.rs`；嵌套 `&once` cross-closure resume；完整 `just test`／
release／selfhost 未跑；ESP32 延后；MCP 仍为 Rust bootstrap。ADR-087 的
63→18 不宣称完成——special forms 仍为 63。

## 首批重复代码退场（2026-12-11）

- `std.cl` 已退役。四个方言宏经 `zio/shape/cl` 导入或通过模块头 `(shape cl)` 启用。原生形式与 prelude 宏的合同直接运行，Shape 合同覆盖求值顺序、含 `nil` 的列表、绑定形状、错误和模块范围。
- GitHub Issues 专用能力包与示例已从内置发行树移除。通用能力包合同用本地模块验证发现、清单、未授权拒绝与授权后调用。站点用 `procs` 演示读取清单。
- Linux x86_64 工作树（基线 `95426c66`）实跑均退出 0：`just fmt-check`；`cargo test --locked -p zio-core --test contracts -- cl_compat_contract:: shape_cl_contract:: cl_native_contract:: multiple_values_contract:: cffi_contract::`（84 项）；`cargo test --locked -p zio-lang --test plugins --test example_contract --test py_bridge --test org_syntax_contract`（31 项）；`cargo test --locked -p zio-lang --test package_manager_contract js_foreign_require`（3 项）；`bash tools/project-status.sh --check`。站点 `build-map-graph`、`build-site-graph`、`build-star-graph`、`build-assets` 通过。
- 实跑确认两个旧 `require` 均按模块名拒绝，重建后的 API、地图和搜索索引已移除旧模块。Chromium 本地静态预览确认字符串教程可跳转至 CL Shape 页，能力包和模块装载示例正常渲染。原生 SSR 应用预览两次未开始监听，浏览器证据仅覆盖生成的页面。
- 未运行全量回归、发行档和自举档。paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530` 当前会话无可用连接器，本批未同步。

## M1 首轮推进（2026-12-11）

- 控制语义。`magpie/group/cheap` 子代理修复间接 `perform` 的子句中止和一等浅处理器的跨闭包 `&once` 恢复，加入三个回归。定向 `cargo test --locked -p zio-core --test contracts` 通过 545 项，覆盖效应、续体、资源退出、调度、嵌入与协议镜像。`just test-org-syntax org_corpus --nocapture` 执行 340 个源块，原手册续体示例 stdout 为 `((a b) (only (:finished :end)))`。`self_hosting` 的三个快速合同通过，覆盖 HOF 制品一致性、程序行为对照和非法制品拒绝，三阶段固定点仍开放。
- Native I/O。修复原子写在碰撞时保留他人临时文件、失败时删除自己创建的临时文件，以及 `mkdir`、`remove` 的递归参数。`async_fs_open_contract` 6 项、`reduction_preempt_contract` 9 项通过。宿主 `authority_stream_contract`、`storage_contract`、`sidecar_probe`、`disk_queue_contract` 合计 20 项通过。带有两个真实 Native CLI 测试目标的 `native_cli_` 筛选通过 9 项，1 项显式跳过。已验证默认处理器正常和异常退出都关闭流、用户可拦截或转发 `FSOpen`。退出钩子的嵌套 VM 当前拒绝将 `StreamClose` 转发给外层用户处理器，旧回归保留并注明阻塞。异步打开覆盖实际文件、同 VM 进度、拒绝、超时、取消、迟到句柄关闭。`:create-new` 保持同步，异步原子写取得临时路径所有权的取消窗口仍须单独验收。
- C 出站与 Rust 入站。构建期类型化 C 包装验证授权、类型转换、回调屏障和释放后拒绝。通过生成的 C 头与 Rust 声明链接 zlib 1.4，从生产 VM 调用 `crc32` 得到 `3421780262`。`Session::call_export` 可按 `.zioc` 声明导出名调用，复用预算、授权和结构化错误。C SDK、持续装载会话及原生包装包装载仍有专项合同待定。
- 外语包。`cargo test --locked -p zio-lang --test package_manager_contract -- js_foreign py_foreign_require --quiet` 在 Linux x86_64 通过 13 项。项目 `#py` 复用 JS 的锁定归档校验，`zio-py.json` 声明导入模块和函数名，启动器显式传入解释器与桥脚本，退出时先关闭会话再移除暂存目录。拒绝未授权、缺声明、摘要不符和解析到外部的模块。`cargo test -p zio-py` 通过 15 项，`py_bridge` 通过 2 项。校验 lodash-es 4.17.21 的 npm 摘要，将已校验的 more-itertools 10.0.0 wheel 重打包。移除 registry 路径并运行 `zio pkg install --offline --frozen` 后，手册示例 stdout 为 `firstReleaseCli`、`10`。用向量调用 lodash `chunk` 时，当前 QuickJS 路径明确拒绝向量入参。
- Wasmtime 29.0.1。通过 `zio build --target wasm-wasi` 构建真实制品。旧文本及字节入口在 preopen 与 grant 同时成立时正常，拒绝外部路径和最终或中间符号链接，拒绝写入后原文件保持原字节。显式声明 `(module zio/io (edition 1) …)` 的制品走 `FileStream`，真实写入 `abcdefghij`，随后分块读取、seek 与 EOF 的 stdout 依次为 `abcd`、`6`、`ghij`、`0`。缺 grant 或缺可达 preopen 都被拒绝。无模块声明的库装载、显式包装内 `write-text` 的自限定宏引用，以及 WASI 的目录变更和 `:atomic` 仍开放。Node/uvwasi 实测未满足 nofollow 权限合同。`cargo check --locked -p zio-core --target wasm32-unknown-unknown --features wasm` 通过。

首发剩余前置包括 VM 退出钩子、完整文件和子进程流、TCP/TLS/流式 HTTP、外语值映射、C SDK 与三阶段自举。原生验证在 Linux x86_64 完成。macOS、Windows、浏览器新制品以及全量发行门本轮无运行证据。

## M1 第二轮推进（2026-12-12）

- Native 文件与 VM 等待表。通用等待接口拒绝伪造 `FSOpen` 完成，宿主请求身份随内部挂起交接。`FileStream` 构造失败时立即关闭句柄。原生回调内部走同步根处理器，保留回调外层的 Rust 调用帧。宿主等待以最近的 VM 定时器为上限。`zio/io` 的 `file-exists?` 区分缺失路径和权限拒绝。
- Linux x86_64 使用 `RUST_MIN_STACK=134217728`，退出码均为 0。`cargo test --locked -p zio-core --test async_fs_open_contract --test reduction_preempt_contract --quiet` 分别通过 8 项和 9 项。`cargo test --locked -p zio-core --test contracts scheduler_contract:: --quiet` 通过 35 项。`cargo test --locked -p zio-lang --test io_async_open_contract --test io_stream_contract native_cli_ --quiet` 分别通过 4 项和 5 项，退出钩子旧合同仍显式跳过 1 项。
- 调度与子进程补充验收。就绪队列持续有计算任务时，到期定时器仍会恢复等待者。纤程失败时先结清已排队的取消。`cargo test --locked -p zio-core --test contracts -- scheduler_contract:: host_io_contract:: --quiet` 通过 50 项。加入定时器回归后，`reduction_preempt_contract` 通过 10 项，`async_fs_open_contract` 通过 8 项。`cargo test -p zio-proc` 通过 18 项，覆盖已关闭 stdout 的零等待 EOF、活跃空管道超时，以及非零退出在原始流与帧接口上的区别。现有子进程读取、写入与回收仍同步调用，尚未经过 VM Reactor。

### 用户入口复验

本节使用 Linux x86_64 工作树，基线 `95426c6`，`RUST_MIN_STACK=134217728`。浏览器引擎从同一工作树临时重建。下列定向检查和烟测退出 0，发行树另行验收。

| 范围 | 实跑结果 |
| --- | --- |
| Native I/O | `cargo test --locked -p zio-host --test tcp_contract --test disk_queue_contract` 通过 14 项和 8 项。CLI 的 `io_tcp_contract` 验证磁盘与 TCP 同 VM 推进、短读、EOF、取消、超时、拒绝和关闭。取消挂起的 `accept` 后，同一监听器可接受下一条连接。`io_async_open_contract` 4 项，`io_stream_contract` 21 项通过、1 项显式跳过。`cargo test --locked -p zio-proc --test bounded` 18 项通过。 |
| TCP 命名端点 | `cargo test --locked -p zio-host --test tcp_dns_contract --test tcp_contract` 通过 8 项和 14 项，`zio-host` 库的解析许可合同通过 1 项。命名端点由宿主在同一绝对期限内解析一次，每个结果分别按端点授权校验，只拨已授权的确切地址；没有授权能覆盖该端口时在解析前拒绝；主机名为空或超过 253 字节按 `invalid-input` 拒绝；取消请求后解析任务仍持有容量许可，晚到结果被丢弃。`io_tcp_contract` 通过 4 项：真实 CLI 以 `(tcp-connect "localhost:PORT")` 经 VM 调度器完成握手与双向字节，并分别验证解析后未授权与解析前拒绝。`tcp-listen` 仍只接受数字 IP；候选按顺序拨号并共享同一期限，不做 Happy Eyeballs。 |
| Rust 持续嵌入和 C 包装 | `cargo test --locked -p zio-core --test contracts -- ffi_embed_contract:: cffi_contract:: effect_contract:: effect_identity_contract:: host_io_contract:: scheduler_contract::` 通过 204 项。`ModuleSession` 保留已装载模块的状态，拒绝同名重载、私有导出和跨调用续体。验证装载失败回退、每操作独立 fuel、原生回调共用预算、零授权和关闭。用本轮 Cargo 构建的 `zio-core`、生成的 C 头与 Rust 声明，经 `cc -std=c11 -Wall -Wextra -Werror` 链接 zlib 1.4，生产 VM 对 `123456789` 的 `crc32` 返回 `3421780262`。 |
| 真实外语包 | `cargo test --locked -p zio-lang --test package_manager_contract -- js_foreign py_foreign_require` 13 项通过。`collection_interop_contract` 19 项通过，`package_mode` 7 项通过、1 项忽略。以不存在的 registry 路径运行 `zio pkg install --offline --frozen` 后，lodash-es 4.17.21 的向量求和返回 `10`，嵌套 Map 查询返回 `42`，`chunk` 返回 `#js<engine>:<slot>`。more-itertools 10.0.0 的 `first` 返回 `10`。托管包函数目前接收数据参数，复合返回句柄直接回传到另一包装函数的合同仍开放。 |
| 语言和自举 | `async_fs_open_contract` 8 项、`reduction_preempt_contract` 10 项、`declare_contract` 16 项通过，`amop_contract:: slot_type_contract:: protocol_contract::` 合计 55 项通过。`self_hosting` 通过 3 个快速合同，2 个慢门保持忽略。 |
| 三目标制品 | `bundle_contract` 17 项通过，WASI 项通过 Wasmtime 29.0.1 实跑。以 `zio compile examples/toolchain/app.zio` 生成一份 `.zioc`，SHA-256 为 `6778fbd9c7d28ebe779d295378ed2bcf370be4c4938c198072af5c2203025b30`。经 `zio build` 分别生成 Native、Browser 和 WASI 制品。Linux Native、Wasmtime、Node 的 WASM harness 和 Chromium 均观察到 `49`、`50`。Chromium 页面结果为 `nil`，尝试读取存在于宿主目录但未打包的文件时返回 `zio-error`。 |
| WASI 目录与原子写 | `zio build --module zio/io=libs/zio/io.zio --target wasm-wasi` 打包无模块头的标准库，脚本中以 `:zio.io` 导入。Wasmtime 使用 `--dir HOST::/mnt` 与程序参数 `--grant /mnt/granted`，实跑递归 `mkdir`、`:atomic` 写、授权根内改名、跨授权根改名拒绝和删除文件，输出 `complete`、`true`、`complete`、`false`。拒绝后原文件仍可完整读取，操作完成后目录无临时文件。分别省略 grant 和 preopen 均拒绝，未创建目录。打包检查与运行时使用同一模块身份，重复声明同一个模块的点式和斜线别名会拒绝构建。修复后定向复跑 `bundle_contract` 的缺失或重复依赖、分离模块、无头和带头 I/O 库、封闭装载共 5 项通过。 |


## M1 第三轮推进（2026-12-12，IO/FFI 地基与退出钩子）

- TLS 客户端与服务端。`langs/core/src/io.rs` 的 `TlsMode`/`NetRequest::TlsUpgrade` 在已授权 TCP socket 上原地升级（同一 socket id，失败或取消则 id 消失），ring-only rustls，`roots: None` 用 webpki 内置根、`Some(PEM)` 是该次握手唯一信任根，无 insecure 开关。`contribs/native/host/src/transport/tcp.rs` 以 `try_lock` 拒绝并发升级（`resource-busy`），握手在请求期限内完成，读写走 TLS 半流并 flush。独立复跑：`cargo test -p zio-host --test tls_contract --test tcp_contract --test tcp_dns_contract` 通过 7+14+8 项；`cargo test -p zio-lang --test io_tls_contract --test io_tcp_contract` 通过 3+4 项（含错误主机名 `tls-verification-failed`、IP 字面量、取消即关、读 deadline）。
- 流式 HTTP（纯 Zio）。`libs/zio/http.zio` 提供 `http-request`/`http-listen`/`http-accept`/`http-respond`/`http-serve`/`http-read-chunk`，Content-Length、chunked 双向、HTTP/1.0 close-delimited、HEAD/1xx/204/304 无正文，头与正文限额为 400/413/431 类拒绝；https 经 `tls-connect`（`:roots`、`:tls`），客户端正文默认 64 MiB 上限、`nil` 关闭。`cargo test -p zio-lang --test http_contract` 10 项通过（缓冲回显、双向 chunked、慢客户端不阻塞同 VM 其他请求、限额、keep-alive 两请求后关闭、畸形请求 400 后监听器继续服务、https 自签根与不可信根、客户端上限、1.0 无长度、HEAD/204 不等待正文）。热路径全为普通函数；通用方法体不能挂起（见残余项）。
- 子进程流接入 Reactor。`AsyncProcHost`（`ProcRequest`/`ProcOutcome`）与 `hostproc.rs` 复用调度器 `HOST_IO_OP` 车道；宿主 `transport/proc_stream.rs` 每子进程一线程执行阻塞调用、完成经共享队列交回、授权与限额在提交点同步拒绝。`libs/zio/proc.zio` 以 `Process`（`ExclusiveResource`，close=kill+reap 恰好一次）暴露 `spawn-process`/`process-read-chunk`/`process-write-chunk`/`process-close-stdin`/`process-wait`/`process-kill`，字节流、0 长度=EOF、`:stream :stderr`。删除旧 NDJSON `host/process-*` 面并迁移示例。`cargo test -p zio-host --test proc_stream_contract` 10 项、`cargo test -p zio-lang --test io_proc_contract` 1 项通过（分块 stdout 与小于上限的读不丢字节、stdin EOF、退出码/信号、读超时非 EOF、迟到完成丢弃、挂起读期间 close 立即杀组并回收、单子进程不拖累另一进程、提交点拒绝、stderr 独立通道与上限、短生命周期不取消 spawn 等待、**低 NPROC 配置在忙碌桌面仍可 spawn**）。取消的 `WriteStdin` 可能已写入、stderr 为封顶尾部，均写入库注释与合同名。
- VM 退出钩子同帧执行。`after` 钩子在正常退出与 unwind 两路径都作为同循环普通帧运行：钩子返回值丢弃、调用方体交付与多值保留、被中断 episode 按原 owner 深度续走；钩子内 `perform` 命中**恢复**的处理器时转移在原循环落点（decline 仍需 handle exit，保留 S1 类型拒绝）。修复了 `effect_contract` 的 owner 坐标回归与原子写临时文件清理。独立复跑：`cargo test -p zio-core` 全绿（0 失败，3 个既有忽略）；`cargo test -p zio-lang --test io_stream_contract` **22/22**（`native_cli_closes_exactly_once_on_error_and_normal_exit` 已去 `#[ignore]`）；`host_io_contract` 的 atomic 4 项与 `effect_contract` 94 项通过。`cargo test -p zio-lang --test io_proc_contract` 的取消 unwind 关闭路径同批通过。
- 版本化 C 嵌入 SDK。`contribs/native/c-embed` 提供 ABI 0.1 头（major/minor、能力位、`struct_size` 协商的结果与选项结构、同目标约束、线程亲和、回调重入拒绝、panic 捕获）；`zio_session_open/load/call/eval/close` 与结果释放。`cargo test -p zio-c-embed` 通过（同一 C 程序分别对当前与冻结头编译运行）；`tools/package.sh c-embed` 产出 `include/zio.h` + `lib/libzio_embed.a` + manifest，打包树上的 `cc` demo 全项 PASS（add=42、文本/字节/BigInt 往返、宿主回调、未声明导出后会话可继续、双会话隔离、跨线程 `ZIO_ERR_THREAD`、fuel 耗尽后可恢复、`(host/exit 3)` 不终止宿主、截断 `struct_size` 拒绝且 guard 不变、重复 close）。
- 外语值合同。JS 句柄可回传且身份保持（`js/handle-{type,get,set,call,length,keys,json,release}`，跨引擎/已释放具名拒绝，capability 命中路径复核；`zio-js` 99 项）。Python 值信封 `{"__zio_bytes__": base64}` 双向、保留键拒绝、i64 精确、非有限数拒绝、异常映射（`zio-py` 16 项、`py_bridge` 8 项、`py_foreign` 7 项）。限制：形状恰为 `#js<engine>:<slot>` 的字符串不能作为文本跨界；Python 值树整体深度上限 64。
- app 模式流式文件面。`--app` 现按授权根装配 ADR-091 流宿主（`external_mounts` → `VfsHost::new_mount_only` → `ScopedFsHost(StdIoHost, vfs)`）并接异步 `FSOpen`；未挂载路径与相对路径为 `capability-denied`，不再落内存工作区；嵌套授权根只保留最外层挂载。探针实跑：读 `:app-root`、写 `:root` 成功，`/etc/hostname` 与相对路径拒绝。`vfs_contract` 5 项、`mount_contract`/`authority_stream_contract` 通过。
- `try` 子句形状。`(try body (catch …) 尾随形式)` 曾把 catch 当普通体表达式静默丢弃；三面（Rust `do_try`、自举 `zc-try`、元求值器 `zi-e-try`）现以 `invalid-form` 拒绝，非尾部 `(finally …)` 保持普通表达式。`control_macros_contract` 2 项与 `try_catch` 相关 7 项通过，Org 语料 23/23 不变。
- 三个首版验收工程。`examples/acceptance/{cli-tool,service,interop}` 各带 `run.sh`，从 `tools/package.sh` 装配的发行树启动：cli-tool（多模块、1 MiB 分块计数 16、jail 内 `/usr/bin/cat` 回显、原子写失败保留旧字节且无临时文件）、service（HTTP 201 回显、慢客户端不阻塞快请求、fixture CA 的 https 200、取消挂起读后恰好一次关闭且复用被拒）、interop（jail 内 zlib 子进程压缩/解压 64 KiB 往返、打包 C SDK 的 `cc` demo 全项 PASS）。`cargo test -p zio-lang --test acceptance_projects` 一次跑完三个工程（237s）。
- 门禁（Linux x86_64，最终树）。`just check` 4/4（fmt、版本、lint、272 单元）。`just verify release` **11 pass / 0 fail / 1 skip**，27.5m，2513 项：contract 2500 通过（全量 workspace 合同，含 `acceptance_projects`、`http_contract`、`io_proc_contract`、`proc_stream_contract`、`tls_contract`、`http_contract`、Org 语料 23/23）、lsp、mcp、contribs-python 13、wasm、build-cli（release CLI）、release-consistency；contribs-tensor 因缺 torch 按环境跳过。`build` 门排除 `zio-wasi`：它是 wasm32-wasip1-only 二进制，直接导入 `wasi_snapshot_preview1`，主机构建无法链接，WASI 产物走 `zio build --target wasm-wasi`。Org 语料单例墙钟从 60s 放宽到 180s：`--lib-dir` 下 `zio.io` 冷装载约 50s，并发 worker 下曾把两个只 require `zio.proc` 的文档块误判为挂死。

- 自举。`RUST_MIN_STACK=134217728 cargo test --locked --release -p zio-core --test self_hosting -- --ignored` 完成，1 通过、1 失败（8030.84 秒）。三阶段固定点合同通过。编译后编译器的程序行为合同在 `trivial.zio` 执行时把 VM 上报的可恢复条件 `oops` 判成了 Stage 0 回退。观察器现区分编译与执行阶段，保留编译期源码检查、编译器源码检查和运行结果断言。程序行为慢门正在单独复验。

**仍阻断首发**。通用方法体内的 `perform` 无法挂起，文件读写等其余文件操作仍走同步通道。编译后编译器的程序行为慢门、macOS/Windows 原生验收及 Browser/WASI 最终制品复验尚缺本轮通过证据。原生包装包的运行时装载仍为提议，C 宿主嵌入已按 ADR-094 部分采纳落地。


## 工作纪律

行为改动合同先行（红 → 绿）；验收命令、退出码与未测范围如实记录；五门验收纪律见 [AGENTS.md](../../AGENTS.md)。

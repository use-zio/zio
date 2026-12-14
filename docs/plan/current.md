# 当前里程碑：M1（v0.1.0 通用编程底座）

> 总路线、阶段依赖与能力分层见 [roadmap.md](roadmap.md)。本文件是 M1 的活台账：工作包状态、IO/FFI 可用性门、ADR-094 采纳承诺、冲突与提案、风险登记；下半部分保留**历史证据**（旧范围原样留存，不回改）。语义决定见 [ADR](../design/adrs.org)；三轴状态口径见 [README.md](README.md#三轴状态口径)。

## 1. 版本与 edition

| 轴 | 载体 | 当前值 | 首版动作 |
| --- | --- | --- | --- |
| 发布版本 | `Cargo.toml` `[workspace.package] version` | `0.0.1`（开发基线） | `v0.1.0` 是里程碑决定，只在专门的 release MR 由 `tools/bump-version.sh` bump |
| 包语义面 | 包声明 `(edition 1)`、`zio.lock` schema 2 的 `:edition` | `edition 1` | 首版不再新增 edition；破坏稳定语义走新 edition（ADR-095 已采纳原则）。ADR-096 与 ADR-097 只批准**它们明确列举的语法方向**的一次性切换（§1.1） |
| 破坏性变更 | 新增显式 Edition | 未发布 | 原则已采纳（ADR-095）：破坏稳定语义走显式 Edition，不借版本号；双 edition 共存与旧 edition 退役细则待定（P1） |

版本号不承担语义兼容承诺：升 minor 不等于语义破坏，语义破坏也不靠版本号表达。详见 [roadmap.md §1](roadmap.md#1-版本轴与-edition-轴)。

### 1.1 ADR-096/097 的一次性语法切换

[ADR-096](../design/adrs.org#adr-096) 与 [ADR-097](../design/adrs.org#adr-097) 已采纳：ADR-096 批准 S1–S7（`defun`/`fn` 主面、统一括号参数表、`call` 入口、`get` 主面、文件头式模块等），ADR-097 收编其中原待决的**多 arity 表面与分派**与**Set／对象读取记法**两条，定为多分支参数表与读法唯一化。两者只批准**它们明确列举的语法方向**；冻结对其余新特性仍然有效，本条不是对开发基线的整体解冻。**本次 ADR-096/097/098 迁移验收已完成（2026-12-14）：完整发布档 12 gate PASS／0 FAIL／0 SKIP，末项 `test-self-host-raw` 亦通过（明细见本节状态记录）；这不等同于 M1 退出，尚未对外发布、未提交，发布版本与 edition 均不变。**

模块边界按 [ADR-098](../design/adrs.org#adr-098) 与 [R-MOD-14](../design/spec/10-modules.org) 验收，细化 S7，不新增 Edition 或冻结例外；语法切换已落盘，模块面（文件模块 18/18）已过并纳入本轮发布档。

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

特殊形式 63 → 18 的收敛仍按 ADR-087 决定 7 作为**迁移**单独推进，不是本切换的门。

## 2. M1 退出条件与必达链

**退出条件（必达）**：在至少一个具名 Native 目标（首选 Linux x86_64）上，从发行归档干净安装，构建含锁依赖的多模块 CLI 项目并在断网条件复跑，在**无源码、无原缓存、无 checkout** 的另一台机器上运行；基础文件 IO 可靠（打开、读写、关闭、原子写与取消语义逐项成立）；外部宿主可下载 ADR-094 的 C SDK、编译链接并直接调用导出 v0.1 制品。质量门同时成立：生产入口共享单一 VM 语义，三阶段自举固定点正确，首版行为合同（Lisp-2、效应内核、模块与锁、三相等）保持绿。

首版必达链（[roadmap.md §4](roadmap.md#4-首版最小工程闭环必达链)）：

```
干净安装 → 多模块开发与诊断 → 锁依赖断网构建 → 独立分发异机运行
```

| 必达环节 | 已有证据（来自历史记录，本次重写不复跑） | 缺口 |
| --- | --- | --- |
| 干净安装 | `tools/package.sh core` 装配树；验收工程从树内启动 | 发行归档（tar/zip + 校验）尚无本轮实跑 |
| 多模块开发与诊断 | 模块头合同、宏卫生、格式化幂等、Org 语料 | 特殊形式 63 → 18 收敛未做（仍 63）；诊断质量无用户入口实跑记录 |
| 锁依赖断网构建 | 包管理合同与 `--offline --frozen` 锁字节一致、伪造摘要被拒 | **app 面不装配锁图**（R2），验收工程无法用真实项目验锁的负例 |
| 独立分发异机运行 | 制品在同机实跑一致 | **无源码、无原缓存的异机实跑缺证据** |
| 基础可靠文件 IO | `FSOpen` 异步、退出钩子同帧、原子写提交语义（Linux x86_64） | 其余文件操作同步（R6）；通用方法内挂起（R5）须逐项标注 |
| ADR-094 C 宿主 SDK | 打包树 `cc` demo 全项 PASS | **SDK 未入发行**，外部宿主不可下载（R3） |

**按项声明的发行门（不宣称就不是首发阻断）**：并发 TLS/HTTP 服务、JS/Python/C 出站全套、macOS/Windows、Browser WASM/WASI、Rust 宿主嵌入。各自的合同与工程保留，宣称时按 [roadmap.md §4](roadmap.md#4-首版最小工程闭环必达链) 的证据要求验证；未宣称不得写成已支持。

完全脱离 Rust 的引导、运行和发行属于 v2.0；首发的可移植制品与嵌入合同为替换实现保留边界。

### 2.1 按项声明的前置（宣称该项时生效）

以下条件在旧计划中按「首版必做」登记过。按当前口径，除最后一条属于必达的 C SDK 面外，其余都是对应**声明项**的成立条件，不是全局首发阻断。

- **Windows Native 流打开**：当前在 Native 流打开时显式拒绝；要宣称 Windows，须补足与 Unix 相当的最终句柄约束（授权目录句柄执行打开与写入），并用 Windows 运行器核对正常读写、重解析点拒绝与 rename 两端约束。
- **WASI 流路径**：要宣称 WASI，须贯通发行 payload 的宿主包装，保持外侧 preopen 与内侧 grant 两道权限检查，并解决产物产出依赖 checkout 的问题（R4）。
- **目标特定外语制品**：现有外语锁只解析通用 vendored 闭包；要宣称目标特定 C 包装或 Python 原生扩展，须先确定目标、ABI 与完整依赖身份。纯 Python 复用通用归档，经显式授权的隔离导入会话消费锁定字节与标准库；缺包、摘要不符、未授权各自可测拒绝。
- **首个 C SDK 兼容基线**：首个已发布头文件与运行库共同验证；此后每次兼容改动复用**首个已发布头文件**重链接并运行（A4）。这一条属于必达的 C SDK 面。

## 3. 工作包台账

状态口径：**有记录** = 历史实跑与合同（本次重写未复跑，计数来自历史记录）；**按项声明** = 合同存在，宣称该项时须在本目标复验；**部分** = 有合同但覆盖面或目标证据不足；**未做** = 尚未实施。与 §2 对应：只有必达链与质量门决定首发，其余是宣称时才验的声明项。

| 工作包 | 状态 | 记录 | 剩余与首发要求 |
| --- | --- | --- | --- |
| M1.1 语言语义与 VM | 部分 | Lisp-2 命名、惰性 initform、三相等、精确数值、槽五态有合同；间接 `perform` 子句中止与跨闭包 `&once` 恢复已修；`after` 退出钩子同帧执行（正常与 unwind 两条路径） | 特殊形式 63 → 18 的**迁移**（非新增）；剩余间接 `perform` 面 |
| M1.2 编译、装载与自举 | 部分 | 三阶段固定点合同通过；编译后编译器的程序行为慢门在 2026-12-12 仍为 1 通 1 败（Stage 0 回退误判已修，慢门待复验） | 程序行为慢门复验；`interpreter/*` 反射机制退场；`eval.rs` 收缩为自举前端子集 |
| M1.3 对象与类型 | 部分 | 基础 AMOP、五态槽、初始化与热替换回滚；`declare` 定向 16/16 | ADR-093 Stage 1 剩余面；完整流敏感检查与容器证人按 M2 门验收 |
| M1.4 文件、流与 Reactor | 部分 | `FSOpen` 接专用磁盘工作队列：同 VM 推进、取消、超时、迟到句柄关闭；`--app` 按授权根装配流式文件宿主（`VfsHost::new_mount_only` + `ScopedFsHost`）；原子写提交前保旧文件 | **其余文件操作仍走同步通道**（R6）；通用方法体内 `perform` 不能挂起（R5） |
| M1.5 网络与协议 | 按项声明 | 历史记录含 TCP 连接/监听/接受/流式读写、命名端点逐候选授权、TLS 原地升级（rustls ring-only，无 insecure 开关）、纯 Zio 流式 HTTP | 宣称时须在该目标本轮复验；`tcp-listen` 仍只接受数字 IP，无 Happy Eyeballs |
| M1.6 对外库调用 | 按项声明 | 历史记录含锁定 vendored ESM、授权 Python 解释器桥、构建期类型化 C 包装（zlib `crc32`） | 宣称时须真实包离线安装与断网运行；复合返回句柄回传合同仍开放；原生包装运行时装载仍是提议（§6） |
| M1.7 反向嵌入（C SDK 必达） | 部分 | C 嵌入 SDK ABI 0.1（`struct_size` 协商、线程亲和、回调重入拒绝、panic 捕获），打包树 `cc` demo 全项 PASS；Rust `Session`/`ModuleSession` 共享同一会话合同 | **SDK 未入发行**，外部宿主拿不到可下载的 SDK 与头文件（R3）；Rust 宿主嵌入为声明项 |
| M1.8 工程交付（必达：cli-tool + SDK） | 部分 | cli-tool 从装配树启动并绿；`just verify release` 记录为 11 pass / 0 fail / 1 skip（2513 项，历史记录，本次未复跑） | 验收跑的是 debug 装配（R7）；app 面锁图（R2）；发行归档未在本轮实跑；service/interop 为声明项 |

实施顺序：**K0 内核审定**（语义面与三个质量门）→ **B0 七域基线**（锁链、文件 IO、C 宿主 SDK、模块诊断、VM 语义、自举正确性、FFI 边界）→ 按证据重写或修复 → 发行。M1.1、M1.4、M1.7 的合同先行；M1.2 与 M1.3 在各自前置稳定后接力；声明项（Socket/TLS/HTTP、其余平台、全套出站 FFI）在必达链稳定后再按项复验。应用暂停扩功能，验收工程进入现有合同或 conformance 入口。历史清理、版本变更与对外发布走独立审批及 release 路径。

每包以**用户入口和失败路径的实跑证据**退出；合并前按 [基准方案](benchmarks.md) 测量冷启动、三阶段编译、续体捕获、长会话与流式 I/O，记录延迟、峰值 RSS、活跃句柄与缓冲上限。

必达行参与首发判定；标注「按项」的行只在宣称对应能力时验证，不宣称则保留合同、不阻断首发。

## 4. IO 首版可用性门

分类：**必达** = 基础可靠文件 IO 与 ADR-094 相关面参与首发；**按项** = 只在宣称对应平台/能力时验证。证据列来自历史记录，本次重写不复跑。

首版 IO 的可用性以**逐操作**判定，不以整体印象判定。每行给出语义归属、取消语义、合同与历史证据状态；未达成的行要么补齐，要么在文档与错误里显式标注不支持，**不得静默退化为同步或走不同语义**。

跨操作的共同要求（对照成熟实现，不改变语义）：文件、管道、TCP/TLS 与 HTTP 体用同一组流操作并保留短读、部分写入与 EOF 的区别；读写有缓冲与可预测的容量上限，慢消费者以背压限制生产者；连接、读写分别有明确 deadline，错误可检查类别与已传输进度。参考 [Go io](https://go.dev/pkg/io/)、[Go net.Conn](https://go.dev/src/net/net.go?m=text) 与 [Tokio 文件 I/O 的阻塞与取消](https://docs.rs/tokio/latest/tokio/fs/#cancellation)。取消可能无法中止已进入内核的文件操作，因此验收覆盖迟到结果与提交顺序；原子 rename 是可见性提交点，崩溃持久性按实际同步合同验证。

| 操作面 | 同步/异步 | 取消与迟到语义 | 合同 | 证据状态 |
| --- | --- | --- | --- | --- |
| 文件打开 `FSOpen`（Native，必达） | 异步，专用磁盘工作队列 | 取消后迟到打开立即关闭原生 `fd` | `async_fs_open_contract`、`disk_queue_contract`、`authority_stream_contract` | 历史记录（Linux x86_64） |
| 文件读写/stat/rename/目录操作（必达） | **同步**（R6） | 不经 Reactor，无迟到完成 | `io_stream_contract` | 历史记录；未异步化，语义须在可用性门显式标注 |
| 流式读写与 `with-file`/`with-open`（必达） | 同步为主；退出钩子同帧执行 | 独占句柄恰好关闭一次；逃逸续体重入报 `continuation-reentered-released-resource` | `io_stream_contract`、`extent_contract` | 历史记录（Linux x86_64） |
| 原子写 `:atomic`（必达） | 同步 | 提交前取消/失败保留旧文件并删除自己的临时文件；提交后只暴露完整新文件 | `io_stream_contract` atomic 项 | 历史记录；临时文件所有权已修 |
| app 模式文件面（必达） | 异步 `FSOpen` + 授权根 | 未挂载路径与相对路径 `capability-denied` | `vfs_contract`、`mount_contract` | 历史记录（探针） |
| 子进程字节流（必达） | 异步，每子进程一线程 | 挂起读期间 close 立即杀组并回收；退出码/信号可查；取消的 `WriteStdin` 可能已写入；stderr 为封顶尾部 | `proc_stream_contract`、`io_proc_contract` | 历史记录；已删除旧 NDJSON `host/process-*` 面 |
| TCP 连接/监听/接受（按项） | 异步，readiness 驱动 | 取消挂起的 `accept` 后同监听器可接受下一条连接；取消即关 | `tcp_contract`、`tcp_dns_contract`、`io_tcp_contract` | 历史记录（Native） |
| 命名端点 DNS（按项） | 宿主解析一次，逐候选授权 | 解析前未授权即拒；取消后迟到结果丢弃 | `tcp_dns_contract` | 历史记录；空主机名/超 253 字节按 `invalid-input` 拒 |
| TLS 升级与读写（按项） | 原地升级同一 socket | 失败或取消则 socket id 消失；握手在请求期限内完成；无 insecure 开关 | `tls_contract`、`io_tls_contract` | 历史记录；名称验证失败为 `tls-verification-failed` |
| 流式 HTTP（按项） | 纯 Zio 实现，https 经 `tls-connect` | 慢客户端不阻塞同 VM 其他请求；正文 64 MiB 上限；畸形请求 400 后监听器继续服务 | `http_contract` | 历史记录（Linux + Wasmtime 自签根） |
| WASI 文件权限（按项） | preopen **且** `--grant` 双门 | 拒绝后原文件仍完整；操作完成后目录无临时文件 | `bundle_contract` WASI 项（Wasmtime 29.0.1） | 历史记录（Wasmtime）；Node/uvwasi 未满足同一 nofollow 合同 |

必达行的未闭合项对应 R5、R6；WASI 行的未闭合项对应 R4，且只在宣称 WASI 时生效。

## 5. FFI 首版可用性门

分类：**必达** = ADR-094 C 宿主 SDK 直接调用；**按项** = JS/Python/C 出站、Rust 宿主嵌入等，只在宣称时验证。证据均为历史记录，本次重写不复跑。

### 5.1 出站（Zio 调外部）

| 路径 | 形态 | 边界 | 合同与证据 |
| --- | --- | --- | --- |
| JS | 锁定 vendored ESM，按 npm 摘要校验 | 仅 vendored ESM 与授权解释器可走；任意系统搜索路径与裸函数签名不在首版 | `package_manager_contract -- js_foreign` 13 项、`collection_interop_contract` 19 项；lodash-es 4.17.21 与 more-itertools 10.0.0 实跑 |
| Python | 授权解释器 + 桥脚本 + 锁定 wheel 重打包 | 缺声明、摘要不符、解析到外部的模块一律拒 | `py_bridge` 8 项、`py_foreign` 7 项、`zio-py` 16 项 |
| C（构建期） | 构建期类型化包装（ADR-082） | 目标、ABI 与摘要须声明；不含运行时装载 | `cffi_contract`；zlib 1.4 `crc32` → `3421780262` |
| 句柄与值 | JS 句柄可回传且身份保持；Python 值信封 `{"__zio_bytes__": base64}` 双向、i64 精确 | 形状恰为 `#js<engine>:<slot>` 的字符串不能作为文本跨界；Python 值树深度上限 64 | `zio-js` 99 项、`zio-py` 16 项 |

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

规范条目 `R-FFI-06/07/08/11` 随 ADR-094 的合同决定更新；在更新前，它们按现行 [ADR-082](../design/adrs.org#adr-082) 解释，不按 ADR-094 的提议半部分解释。

## 6. ADR-094 采纳承诺（不得静默取消）

[ADR-094](../design/adrs.org#adr-094) 于 2026-12-12 **部分采纳**。以下承诺属于首版范围，任何计划、文档或实现调整都不得无声取消；取消或推迟必须写明新的决定与理由。

| # | 承诺 | 首版状态 | 证据 | 缺口 |
| --- | --- | --- | --- | --- |
| A1 | 版本化 C 宿主嵌入：独立 major/minor、`struct_size` 协商、固定宽度标量与指针加长度、默认零授权、会话线程亲和、每调用预算 | 已落地 | `zio-c-embed` 合同 + 打包树 `cc` demo | **未入发行**（R3）：外部宿主无法下载 SDK 与头文件 |
| A2 | 会话与制品：按制品声明的模块与导出名装载/调用，返回结构化诊断；装载失败不提交模块；关闭释放根与宿主资源 | 已落地 | `ffi_embed_contract`、C demo | 无 |
| A3 | 值与所有权：nil/布尔/精确整数/浮点/UTF-8/字节/不透明值；大整数显式无损；释放后与跨会话使用可检查；线程归属拒绝发生在访问堆之前 | 已落地 | C demo（字节/BigInt 往返、跨线程 `ZIO_ERR_THREAD`） | 无 |
| A4 | 兼容验证：既有 ABI 由**已发布头文件**与新运行库交叉验证 | 部分 | 同一 C 程序对当前与冻结头分别编译运行 | 首个已发布头文件尚未产生（依赖 R3） |
| A5 | 原生包装的构建期路径（ADR-082）保持可用 | 已落地 | `cffi_contract`、zlib 实跑 | 无 |
| A6 | 原生包装的**运行时装载**（校验目标、ABI、字节后才执行） | **提议，未实现** | — | 需要平台装载器合同；不可保证的平台改走预链接注册。首版按 ADR-082 的构建期包装，**不得在计划或宣传中被写成已支持** |

A6 的落地需要一份新的 ADR 决定（平台装载器合同与隔离边界），不是实现细节；在该决定出现前，A6 保持提议状态。

## 7. 冲突与提案

### 7.1 已解决的冲突

| 编号 | 冲突 | 处置 |
| --- | --- | --- |
| C1 | 本文件旧版称「C 嵌入、原生包装装载与隔离边界登记为 ADR-094 **提议**，采纳前遵循现行 ADR-082」 | ADR-094 已于 2026-12-12 部分采纳：C 宿主嵌入半部分**已采纳**并落地（A1–A5），原生包装运行时装载半部分**仍为提议**（A6）。旧口径作废，以 §6 为准 |
| C2 | ADR-087 决定 7 要求特殊形式 59/63 → 18，而冻结期禁止新增语言特性 | 澄清：**收敛是迁移不是新增**——以宏等价替换时，行为合同必须同时证明两形一致；特殊形式数量本身不是首版退出条件，但每一步迁移都必须有合同 |
| C3 | ADR-091 要求文件与流操作统一走 `IOStream`/效应面，而首版其余文件操作仍同步 | 处置：首版在 §4 的可用性门**显式标注**同步/异步边界；若要求全部异步化，属实现范围扩张，需单独决定（见 P2） |
| C4 | 本文件 §1 的旧口径称「切换流程细则待定」 | ADR-096 就**它明确列举的语法方向**批准一次性切换，ADR-097 收编其中两条待决（§1.1）；其余切换流程（双 edition 共存、旧 edition 退役）仍待定（P1）。本次 ADR-096/097/098 迁移验收已完成（§1.1：完整发布档 12 gate PASS／0 FAIL／0 SKIP，末项 `test-self-host-raw` 亦通过），尚未对外发布、未提交 |
| C5 | 本文件 §1.1 旧口径称「多 arity 的表面与分派策略」「Set 与对象的读取记法」仍暂不定 | ADR-097 已收编并定案：多分支参数表（固定数优先、不依赖源序、拒绝形态与不匹配错误一处）与读法唯一化（`[]`／`{}`／`#()`／`#{Class :k v}`）。**模块交互与嵌套边界**由 ADR-098 与 R-MOD-14 细化 ADR-096 决定 7 / S7（§1.1）；语法切换已落盘并纳入本轮发布档，无新增 Edition 或冻结例外 |

### 7.2 待决提案（需 ADR，尚未决定）

| 编号 | 提案 | 理由 | 需要谁决定 |
| --- | --- | --- | --- |
| P1 | edition 切换流程细则：双 edition 共存、旧 edition 退役条件、破坏性变更的判定清单 | ADR-096/097 只覆盖其列举的语法方向；正式 Edition 通道的细则仍未定义 | 设计侧（`docs/design/adrs.org`） |
| P2 | 首版是否要求全部文件操作异步化（ADR-091 目标态） | 当前 `FSOpen` 异步、其余同步，是可用性而非一致性问题；全异步化成本与取消语义面需先定 | 设计侧 + 首发范围 |
| P3 | 原生包装运行时装载的平台装载器合同（A6） | 需要逐平台的「校验先于执行」保证与回退（预链接注册） | 设计侧（ADR-094 补充） |
| P4 | WASI 制品的产出路径（预构建 runtime 随发行分发，还是构建期预编译） | 现状依赖 checkout（R4），与「独立分发异机运行」冲突 | 发行 + CLI 打包 |

## 8. 已知风险登记

与 [roadmap.md §6](roadmap.md#6-已知风险登记首发阻断项优先) 同步，细节在此展开。**R1、R2、R3 与必达链直接相关**（锁负例、app 锁图、可下载 SDK）；R5、R6 决定基础文件 IO 的成立表述；R4 只在宣称 WASI 时生效；R7 决定必达工程的验收证据等级。

| 编号 | 风险 | 定位 | 首发要求 | 归属 |
| --- | --- | --- | --- | --- |
| **R1** | **bundle 向量形导入漏检**：`zio build` 的依赖扫描只认 `(require :name)` 关键字/符号头，向量形 `(require [pkg/base])` 的依赖不进 `declared_closure`，缺依赖可能不在构建期被拒 | `langs/cli/src/bundle.rs` 的 `module_names` 取 `items[1]`，向量形落入 `_ => continue` | 扫描覆盖向量形 require（含 `:as`/`:refer`/`:rename`），缺依赖在构建期具名拒绝；补合同 | CLI 打包 |
| **R2** | **app 面不装配锁图**：`--app` 只构造模块根，不装载 `zio.lock` 的包图，外语 require 未在 app 上下文装配，验收工程无法用真实项目验证锁的负例 | `langs/cli/src/main.rs` 的 `app_context` 与 `language_parts` 的锁图装配路径不同 | app 模式装配同一锁图与外语 require 授权面；cli-tool 用**同一真实项目**验证缺锁、缺依赖、篡改摘要三类拒绝，并补**无源码、无原缓存的异机正例** | CLI 应用面 |
| **R3** | **C SDK 未入发行**：SDK 只能在本地 `tools/package.sh c-embed` 打包，核心发行没有附带它，外部宿主拿不到可下载的 SDK 与头文件 | `.github/workflows/release.yml` 只装配语言归档 | SDK 随核心 `v<version>` 发行附带为独立目标归档（不新增标签族、不改 ABI 名称，ABI 自协商），与首个已发布头文件一同产出（A4） | 发行 |
| **R4** | **WASI 制品依赖 checkout**：`zio build --target wasm-wasi` 在仓库根执行 `cargo build -p zio-wasi`，安装后的发行树无 checkout 就产不出 WASI 制品 | `langs/cli/src/bundle.rs` 的 `write_wasi_app` 反推仓库根并调用 cargo | 宣称 WASI 前必须解决（见 P4）：产出不依赖 checkout；否则不得宣称 WASI 可独立分发 | CLI 打包 + 发行 |
| **R5** | **通用方法体内 `perform` 不能挂起**：GF 分派进入方法体后无法挂起，组合 `IOStream` 的 ZOS 方法仍走同步路径 | 2026-12-12 第三轮历史记录 | 必达文件 IO 范围内：补足挂起合同或在 §4 显式标注哪些操作不支持在通用方法内挂起 | VM 调度 |
| **R6** | **其余文件操作仍同步**：`FSOpen` 已异步，其余文件操作走同步通道 | 同上 | 必达：§4 逐操作标注，语义可预期；不得静默 | 宿主 IO |
| **R7** | **验收工程跑的是 debug 装配**：`acceptance_projects` 用 `tools/package.sh` 默认 profile（debug）打包，验收证据不等于 release 制品 | `tools/package.sh` 的 `PROFILE` 默认 `debug`；`langs/cli/tests/acceptance_projects.rs` 不传 `--profile` | 验收工程至少跑一次 release 装配；差异在记录中写明 | 验收 |

## 9. 验收与基准

门禁档位：`just check`（快速，< 2 min）、`just test`（= `just verify ci`）、`just verify wasm`、`just verify release`、`just verify selfhost`（三阶段固定点，release 档，> 1 h）。单次运行产出 `target/reports/latest.{md,json}`。

性能口径一律引用 [基准方案](benchmarks.md)：冷启动、三阶段编译、续体捕获、长会话、流式 I/O 分层测量；结果先校验再计时；冷热不混；缺工具显式 skipped；失败不留工件。没有可信基线前不承诺倍率。

验收记录须含：日期、修订与环境、命令、退出码、结果摘要与未测范围。debug 与 release 装配的差异必须写明（R7）。

## 10. paca 同步状态

paca 项目 `84831034-2dfc-4d7b-8983-a2e2027d6530` 当前会话无可用连接器（`o2ctl mcp list` 仅有 magpie 一个连接器），本目录**未同步**。不据其状态推断任何实现结论，也不以访问失败阻止仓库内工作。

## 历史范围（已归档，保留证据）

以下各节是**旧范围的实跑记录**，按当时的措辞与计数原样保留，不再回改，也不作为当前计划。里面的「下一步」「已知前置」等措辞属于当时；当前的退出条件、工作包状态与风险以本文件 §2、§3、§8 为准。原文在 git 历史（`5f84d33` 及之前）与项目 Notes 冷备份中。

**口径变化说明**：2026-12-13 之前，本文件同时承担「活计划」与「证据台账」两个角色，M0/M1 工作包表与阶段门禁按当时措辞书写。计划部分已按本文件 §1–§9 重写；历史实跑记录（日期、命令、计数、退出码、未测范围）全部保留在下方，未做删改；仅在必要时补充「当时口径」标注。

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

**ESP32 QEMU**：新增 [`apps/esp32`](../../apps/esp32)，用 ESP-IDF 5.5、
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

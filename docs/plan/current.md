# 当前里程碑：M0（瘦身、章程、首版语法）

> 总路线见 [roadmap.md](roadmap.md)；首版语义见 [ADR-087](../design/adrs.org#adr-087)，效应内核修订见 [ADR-088](../design/adrs.org#adr-088)，ZOS/AMOP 与双轨局部装配见 [ADR-089](../design/adrs.org#adr-089)，外语块与工具链收敛见 [ADR-090](../design/adrs.org#adr-090)，Effect-First 文件与流 IO 见 [ADR-091](../design/adrs.org#adr-091)，四级分层调度架构见 [ADR-092](../design/adrs.org#adr-092)，Lisp 原生渐进类型系统见 [ADR-093](../design/adrs.org#adr-093)。

## M0 工程线状态（2026-12-04）

| 任务 | 状态 | 说明 |
| --- | --- | --- |
| 合入 `feat/zio-v0.1-s1-s2`（S1/S2 全门验收基线） | 已完成 | `main` 快进至 `5f84d33`：S1 标签化 handle 子句 + S2 动态效应身份与 callable helpers，效应合同全绿合入 |
| 顶层临时目录清理（`.cargo-home/`、`.dsh-tmp/`、`.toolchain-backup/`、`packs.zio`） | 已完成 | 上层 `zios/` 未追踪残留；小文件快照登记于项目 Notes 后删除 |
| `tools/` 过时脚本清理 | 已完成 | `md2org.mjs`、`test-org-cjk.mjs`、`record-vm-baseline.sh`、`test-record-vm-baseline.sh`、`test-benchmark-contract.sh`、`live-lab.{html,mjs}` 删除；基准统一收口 `just bench`；`a01-browser-harness.mjs` 迁为 `langs/cli/tests/browser-harness.mjs`（`bundle_contract.rs` 仍消费） |
| `docs/plan/` 收敛 | 已完成 | `history/`（59 份）与六份并行计划删除，全文在 git 历史；活文档收敛为 `roadmap.md` + `current.md` + `status.md`；语言章节计划迁 `docs/design/`，ESP32 存档迁 `docs/design/drafts/` |
| `contribs/tensor`、`contribs/python` 解耦 | 已完成 | `contribs/python/zio-lang` 退出 workspace（独立 `Cargo.lock` + 独立门禁 `just test-contribs`）；`contribs/tensor` 纯 Python 单测走同一独立门禁；两者源码保留 |
| `justfile` + 统一整合报告 | 已完成 | `just check` / `test-unit` / `test-all` / `test-self-host` / `build-wasm` / `test-contribs` / `bench` / `report` / `release-check`；`tools/verify.mjs` 每次运行产出 `target/reports/latest.{md,json}` |
| CI 对齐 | 已完成 | `.github/workflows/ci.yml` 各步调用 `just`；Python/tensor 独立 job |
| 首版语法文档（语言线，联合裴相） | 待门下复验 | 总纲合并且 M-1~M-4 已核销，`docs/book/` 七章全特性文档集及导读已落盘并通过 21/21 CLI 实跑与 org-lint，待顾门下复验放行 |

## 已知债务（不阻断 M0，登记追踪）

- `clippy::result_large_err` 已加入 lint 白名单：S1/S2 后 EvalError 体积变大（211 处触发，集中 contribs/native）。M1 error 表达层收缩（Box 化）后摘除。
- `docs/blog/`、`docs/design/adrs.org` 正文中的历史语境引用部分指向已清理的 `docs/plan/history/`：全文均在 git 历史，M1 目录规范化时一并改为历史提交锚点。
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

## ADR-089 / ADR-090 / ADR-091 / ADR-092 / ADR-093 协同定案（2026-12-04 采纳）

在 [ADR-088](../design/adrs.org#adr-088) 基础上，同日完成五项关联设计裁决（均为已采纳设计，待随 M1–M4 分阶段排期实现）：

- [ADR-089](../design/drafts/adr-089-zos-amop-assembly.org)：ZOS 完整 AMOP 五大协议族与快路径位图、双轨局部装配（词法 `with-syntax` + 动态 `Layer` + `Assembly`）、精简槽语法（`:init` / `:arg` 默认同名 / `:scope :class` / 保留 `:reader`/`:writer`/`:accessor`）与缩写全大写命名规范（`IOStream`、`TCPSocket` 等）。
- [ADR-090](../design/drafts/adr-090-foreign-blocks-toolchain.org)：固定词法外语／DSL 块 `#<tag>(params?)<delim>...<close-delim>#`（显式参数头、对称升级定界、Reader 零执行）与外部编译器收敛至 `package.zio` + 授权 Toolchain Profile + `zio.lock`。
- [ADR-091](../design/drafts/adr-091-effect-first-io.org)：Effect-First 文件与流 IO（统一 ZOS `IOStream`、`FSEffect`/`StreamEffect`/`ConsoleEffect`/`NetEffect`、`read-text`/`write-text` 主名保留 `slurp`/`spit` 别名、`with-file` 套用 `Extent(:cleanup :once :reentry :deny)`、根级 `HostIOHandler` 与 Tier 0 / Tier 2 双速执行）。
- [ADR-092](../design/drafts/adr-092-tiered-scheduling.org)：四级分层调度架构（L0 纤程 Reduction 软抢占 + Reactor 融合 → L1 Share-Nothing 多 VM 线程池 + 未启动任务窃取 + `Transferable`/`transfer!` → L2 多进程隔离池 + Shm 数据面 + `SIGKILL` 硬取消 → L3 基于 `.zioge` 摘要的分布式 Actor/DAG + `SimClusterAssembly` 确定性仿真器；演进阶段见 [roadmap.md](roadmap.md)）。
- [ADR-093](../design/drafts/adr-093-lisp-native-type-system.org)：Lisp 原生渐进类型系统（修订 ADR-085 决定 1；零 Reader 改动与 `defun`/`let`/`loop` 原貌不变；L1 一等类型代数与 `defprotocol`/`satisfies?` → L2 统一顶层与块首 `declare`、`(the T expr)`、Occurrence Typing、可选 `:effects` 放行默认与不可变容器 O(1) 类型证人缓存 → L3 VM 与 M4 原生后端拆箱/槽直读特化；演进阶段见 [roadmap.md](roadmap.md)）。

## 工作纪律

行为改动合同先行（红 → 绿）；验收命令、退出码与未测范围如实记录；五门验收纪律见 [AGENTS.md](../../AGENTS.md)。

# 性能与可靠性基准计划

本页定义运行时性能基线的**可执行协议**：七域（启动、编译、函数调用、分派、分配、GC、I/O）各自的负载、窗口、指标单位、可比条件、行为合同，以及重写／回滚的准入裁决。架构分层与"稳定/实验语义"的判定见 [ADR-095](../design/adrs.org#adr-095)，不作重复；合同与实现证据在 `langs/core/tests/`，本页只引用。

语言不以性能为由静默改变精确性、调用规则或权限。**耗时、分配、GC、I/O 字节是四种不同单位，互不冒充**；冷进程外部窗口与进程内热窗口不混报。

## 边界与保留条款

- 本页只定义**七域运行时基线**。精确整数／比例／复数／向量矩阵的对照规则（记录具体算法与后端、精确与近似分组、不把 VM 逐元素循环与 BLAS 调用混成"语言速度"）按 ADR-028／ADR-040 与既有 conformance 合同执行，不在此重复。
- 长会话＝GC 域的搅动稳态合同（存活单元不随运行次数增长），关闭后按 owner 合同释放。
- 预算与取消（P-4，2026-11-10）：VM 燃料按块（N=16）计费，取消／期限／超限拒绝与 `fuel_spent` 中途读取滞后 ≤16 条指令，`fuel_ceiling` 拒绝点在块边界；暂停捕获点仍每指令轮询（ADR-032）。"取消不复活、限额真实生效"的验收语义不变，只是计量粒度如此。
- 跨语言对照（Python／SBCL／Node／Lua／Rust，须声明实现与版本）仍在 `tools/bench.sh` 默认模式执行，本页的七域数字不与它混比。

## 复跑入口（短命令）

```bash
cargo build --locked --release -p zio-lang   # --domains 内部每次都重跑这一步
bash tools/bench.sh --domains                # 七域 release 烟样（约 12s，单样本/域）
bash tools/bench.sh --domains --output /tmp/domains.jsonl   # 单轮落盘；同路径开头即截断
ZIO_BENCH_SCALE=0.02 bash tools/bench.sh --domains          # 秒级合同自检（缩小规模）
bash tools/bench.sh                                # 跨语言控制组（默认模式，行为未变）
```

`--domains` 只跑 Zio 七域，不跑其他语言；默认模式仍是跨语言冷进程控制组。`--domains` 每次运行都执行 `cargo build --locked --release -p zio-lang`，构建失败直接判 `failed`，**绝不沿用旧二进制**；二进制取自 `CARGO_TARGET_DIR`（未设则 `target/`，相对值按仓库根解析，与该次构建的 cwd 一致），不会误用其他 target 目录的旧产物。`--output PATH` 在运行开始时截断该路径（`.tsv` 在运行末覆盖），一个文件只装一轮样本，重复路径不会混入上一轮。两条路径共用同一 `classify()`：程序必须打印与期望一致的 `RESULT` 才采信计时，`failed/timed-out/invalid/skipped` 显式分类，任一项失败使退出码非零。`METRIC <workload> <key> <value>` 行不参与通过判定，作为 `key=value` 记入 JSONL 的 `note`（单位见各域）。

## 七域协议

每一项都是**可复跑的真实工作负载**，源码内联在 `tools/bench.sh` 的 `--domains` 段（与脚本既有风格一致），固定规模由 `ZIO_BENCH_SCALE` 等比缩放。

| 域 | 负载（每进程） | 窗口 | 指标与单位 | 行为合同（先验，失败即停） |
| --- | --- | --- | --- | --- |
| 启动 | `startup_minimal`（`(def x 0)`）、`startup_scalar`（`(+ 1 2)`）、`startup_module`（`require` 一个导出模块） | 冷进程外部（`date +%s%N`，含进程+自举+编译+执行） | 总耗时 **ms** | 退出码 0；`RESULT` 为 0／3／42 |
| 编译 | `compile_n200`：200 个 `defn` + 1 个顶层调用的固定源，`zio compile` 到模块制品 | 冷进程外部（含自举+读+编译+序列化） | 总耗时 **ms** | 计时窗口外做**确定性预检**（同源编译两次、各带超时、字节一致）；窗口内制品与预检参考 `cmp` 逐字节一致且非空才 `RESULT 1` |
| 函数调用 | `call_direct`：`(defn f [x] (+ x 1))`，30 万次直接调用 | 进程内窗口（`monotonic-ms`，**覆盖被测顶层形自身的编译与该形内的循环**），另记外部窗口 | 外部 **ms**；进程内窗口 **ms**（R=30 万，不折算每次调用） | `RESULT = R` |
| 分派 | `dispatch_single`：1 参 GF 3 方法；`dispatch_multi`：2 参 GF 2 方法（类名 `Shape`/`Circle`/`Vehicle`/`Car`/`Truck`，ADR-089 PascalCase），各 20 万次 | 进程内窗口 + 外部 | 外部 **ms**；进程内窗口 **ms**（R=20 万，不折算每次分派） | `RESULT = 2×R`（每调用返回 2） |
| 分配 | `alloc_instances`：构造 5000 个带槽实例并保留 | 冷进程外部（分配量本身不是时间） | `(gc-collect)` 的 `total-allocated` 差值，**Gc 单元数**（cells，非字节） | `RESULT = N`（实例数）；`cells` 仅记录 |
| GC | `gc_sweep`：在 5000 实例的存活集上连续两次强制回收，再做 5000 次"造了就丢"的搅动 | 冷进程外部；暂停用 `monotonic-ms` 包住一次 `(gc-collect)` | `collections`（次数）、`collected_delta`（单元数）、`live_cells`（单元数）、`pause_ms`（**ms**）、`steady_grown`（单元数） | 两次回收后 `live-cells` **完全相等**（幂等）；搅动后 `live-cells` 增长 <16，否则程序自己 `error` 退出（判 `failed`） |
| I/O | `io_file`：`spit` 64 KiB 再 `slurp` 回读；`io_stdout`：`write-stdout` 64 KiB | 进程内窗口 + 外部 | `bytes`（**字节**）；窗口内 B/s 只记上界 | `io_file`：`RESULT = "<len>-true"`（长度相等且逐字节相等）；`io_stdout`：复用同一次运行捕获的 stdout，在 `completed` **之前**核对实际写出的第 2 行长度与内容，不符走与其他 `invalid` 相同的路径；`RESULT = bytes` |

### 各域的可比条件与准入

**通用可比条件**（任一不满足即不可比）：同机、同 OS/内核、同 CPU 与核数、同 `target/release/zio`（记录 sha256）、同 `ZIO_BENCH_SCALE`、同 CPU 频率策略、同工作区状态；冷窗口数字只与冷窗口比，热窗口只与热窗口比；跨机器、跨 scale、跨引擎（`zio-vm-perform` / `zio-compile` / Criterion `stage0_ast` / `vm_execute_precompiled`）一律不混。

**启动**：外部窗口包含进程创建与整套自举，故它是"首次可用"成本上限，不是裸二进制加载时间；与之比较时两边都必须走同一条 `zio script.zio` 入口。拆分自举成本只能用同机连续对照，不得跨机相减。**重写准入（提议）**：外部中位数不劣于基线 +10%，且绝对增量不超过 +5 ms。

**编译**：窗口包含自举，编译本身 ≈ 该窗口 − 同机启动窗口（派生值，必须标注为派生）。制品确定性是硬合同，非确定性直接判失败。**重写准入（提议）**：同一源不劣于基线 +10%，制品仍确定性非空。

**函数调用／分派**：进程内 `SELF_MS` 覆盖被测顶层形自身的编译与该形内的循环，所以它只是"该形窗口"，**不是纯调用／纯分派成本**，不折算 ns/操作；外部窗口含自举与整文件编译，只作参照。两边都不做消除性优化，结果必须被使用。分派必须与直接调用同报告，不得把直接调用窗口当成"分派开销"。**重写准入（提议）**：固定 R 的进程内窗口中位数不劣于基线 +5%，且同一进程内直接调用窗口不得同时退化。

**分配**：单位是 Gc 单元（cells），**不是字节、不是时间**；字节级分配量当前不可观测（见缺口）。**重写准入（提议）**：同一负载的 cells/实例不增加；若重写改变对象布局，须同时给出字节或 RSS 的独立证据，不能用 cells 下降声称"更省内存"。

**GC**：暂停用 1 ms 分辨率的 `monotonic-ms`，短窗口只能给上界；`collected_delta` 对无环垃圾恒为 0（无环垃圾由引用计数即时释放，sweep 只处理环）——这是本实现的**行为特征**，不得报道成"GC 不回收"。**重写准入（提议）**：幂等与搅动稳态合同必须绿；`pause_ms` 不增；若重写改变回收策略，须补环回收的实测（当前 CLI 可观察面不提供）。

**I/O**：单位是字节与派生 B/s；文件负载在脚本目录（授权根）内落盘，回读必须逐字节相等。1 ms 分辨率下 64 KiB 的 `self_ms` 只有 2 ms 量级，B/s 只能作数量级参考，不能宣称 p99。**重写准入（提议）**：同字节数的中位数 B/s 不低于基线 −10%，回读一致性合同绿。

**统计与裁决纪律**：上述百分比门限是**提议**，须在干净版本、同机、每域 ≥5 个独立进程样本（报中位数与离散度）后由维护者确认；单样本（含本页烟样）只能证明"可跑、可验"，不能作准入证据。高分位需要足够样本，禁止用 5 次运行声称 p99。限时只终止不合格运行，不当成完成耗时。RSS、语言堆、存活对象是三个不同指标，分开记录。

## 输出与状态

每个结果至少含：`language`（含域名，如 `Zio/call`）、`engine`、`workload`、`status`、外部窗口 `external_ms`、热窗口 `self_ms`、已验证的 `result`、`note`（域指标 `key=value`）。状态语义：`completed` 结果已验计时有效；`failed` 非零退出；`timed-out` 超时；`invalid` 结果不符；`skipped` 缺工具。CLI 输出不隐瞒失败，失败运行不留"半截"成功结论。

## 已有覆盖与缺口

| 域 | 已有覆盖 | 缺口（本轮未测） |
| --- | --- | --- |
| 启动 | `--domains` 三项冷窗口；默认模式 `zio-vm-perform` 冷行 | 峰值 RSS 与"首次输出延迟"：本机无 `/usr/bin/time -v`，需宿主侧 launcher 采样 |
| 编译 | `--domains/compile_n200`；Criterion `vm_compile/`（进程内、排除自举） | `zio compile` 的制品字节数未入 JSONL；Criterion 热编译本轮未跑（需 bench profile 构建） |
| 函数调用 | `--domains/call_direct`；Criterion `stage0_ast/fn_call`、`vm_execute_precompiled/recursion_unit`；`bench.sh` 默认模式 `fn_call_10M` | 预编译制品的纯热执行从 CLI 不可达，只有 Criterion 面 |
| 分派 | `--domains/dispatch_single`、`dispatch_multi`（VM 面，新增）；Criterion `stage0_ast/gf_dispatch_*`（AST 面） | 方法增删后的缓存失效只有语义合同，没有计时负载 |
| 分配 | `--domains/alloc_instances`（cells） | 字节级分配量、分配速率（cells/s）未暴露；分配与 GC 暂停需分列 |
| GC | `--domains/gc_sweep`（幂等、搅动稳态、暂停、计数）；`(gc-collect)` 语言面 | 暂停**分布**（p50/p99）受 1 ms 时钟限制不可得；环回收的 CLI 观测点在脚本面不可构造（由 `heap_lifecycle_contract` 覆盖） |
| I/O | `--domains/io_file`、`io_stdout`（字节、回读一致） | 长流/背压、socket/HTTP、stdin 帧协议的吞吐 |

已退役的历史工件（`benchmarks/history/`）保持原文，不与本页数字比较。采样与入口的实情见 [`benchmarks/README.md`](../../benchmarks/README.md)：每次运行每个 workload 只采一个独立进程样本，`--output` 每轮截断，重跑即另一样本；下文烟样采集于本轮脚本修正之前，只证明"可跑、可验"。

## 本轮真实小样本（2026-12-13，**脚本修正前采集**）

**归属**：工作区 `HEAD 95426c6`，工作树**不干净**（138 文件改动，10582 插入 / 1962 删除）；`target/release/zio` sha256 `7efbcb55…38e9b9`，`cargo build --release -p zio-lang` 报告已是最新（0.12s，无重编），故该二进制对应当前工作树，但**不对应任何已发布修订**。该样本采集于本轮 `--domains` 修正（强制 locked 构建校验、编译产物 `cmp`、stdout 实际输出核对、PascalCase 类名）之前；修正后的数字由验收方小样本采集，本页不臆造。

**环境**：Linux 6.18.67-1-lts x86_64；AMD Ryzen 9 6900HX（16 线程）；32 GiB 内存；rustc 1.100.0；release profile = `opt-level=3, lto=thin, codegen-units=1, strip`；CPU governor = **powersave**（频率不稳定，倍率结论不可用）；无 `/usr/bin/time`、无 hyperfine。命令：`ZIO_BENCH_SCALE=1 bash tools/bench.sh --domains --output /tmp/zio-domains-2026-12-13.jsonl`，11 项全部 `completed`，退出码 0，用时 11.2 s，每条工作负载 1 个独立进程样本。

| 域 / 负载 | 外部 ms | 进程内窗口 ms | 结果（已验证） | 域指标 | 说明 |
| --- | ---: | ---: | --- | --- | --- |
| startup/startup_minimal | 137 | — | 0 | — | 冷进程地板 |
| startup/startup_scalar | 132 | — | 3 | — | 冷进程地板 |
| startup/startup_module | 149 | — | 42 | — | 含一次模块加载 |
| compile/compile_n200 | 2112 | — | 1（确定性非空） | — | 编译本身 ≈1975 ms（该窗口 − 同机启动窗口，派生） |
| call/call_direct | 348 | 199 | 300000 | — | 30 万次调用的形窗口（含该形编译+循环），不折算每次 |
| dispatch/dispatch_single | 502 | 337 | 400000 | — | 20 万次分派的形窗口，同上 |
| dispatch/dispatch_multi | 571 | 400 | 400000 | — | 同上 |
| alloc/alloc_instances | 680 | — | 5000 | cells=5845 | ≈1.17 cells/实例（含循环与构造机制） |
| gc/gc_sweep | 805 | — | 5000 | live_cells=5637, collections=1, collected_delta=0, pause_ms=3, steady_grown=0 | 5637 存活单元上单次强制回收 ≈3 ms；无环垃圾 sweep 计数 0 |
| io/io_file | 368 | 2 | 65536-true | bytes=65536 | B/s 上界 ≈32 MiB/s（窗口含该形编译，1 ms 分辨率） |
| io/io_stdout | 347 | 2 | 65536 | — | 同上；修正后另核对实际输出字节 |

原始样本（JSONL 逐行，未改）：

```
{"language":"Zio/startup","engine":"zio-vm-perform","workload":"startup_minimal","status":"completed","external_ms":137,"self_ms":null,"result":"0","note":""}
{"language":"Zio/startup","engine":"zio-vm-perform","workload":"startup_scalar","status":"completed","external_ms":132,"self_ms":null,"result":"3","note":""}
{"language":"Zio/startup","engine":"zio-vm-perform","workload":"startup_module","status":"completed","external_ms":149,"self_ms":null,"result":"42","note":""}
{"language":"Zio/compile","engine":"zio-compile","workload":"compile_n200","status":"completed","external_ms":2112,"self_ms":null,"result":"1","note":""}
{"language":"Zio/call","engine":"zio-vm-perform","workload":"call_direct","status":"completed","external_ms":348,"self_ms":199,"result":"300000","note":""}
{"language":"Zio/dispatch","engine":"zio-vm-perform","workload":"dispatch_single","status":"completed","external_ms":502,"self_ms":337,"result":"400000","note":""}
{"language":"Zio/dispatch","engine":"zio-vm-perform","workload":"dispatch_multi","status":"completed","external_ms":571,"self_ms":400,"result":"400000","note":""}
{"language":"Zio/alloc","engine":"zio-vm-perform","workload":"alloc_instances","status":"completed","external_ms":680,"self_ms":null,"result":"5000","note":"cells=5845"}
{"language":"Zio/gc","engine":"zio-vm-perform","workload":"gc_sweep","status":"completed","external_ms":805,"self_ms":null,"result":"5000","note":"live_cells=5637 collections=1 collected_delta=0 pause_ms=3 steady_grown=0"}
{"language":"Zio/io","engine":"zio-vm-perform","workload":"io_file","status":"completed","external_ms":368,"self_ms":2,"result":"65536-true","note":"bytes=65536"}
{"language":"Zio/io","engine":"zio-vm-perform","workload":"io_stdout","status":"completed","external_ms":347,"self_ms":2,"result":"65536","note":""}
```

**本次不可用／未测**：峰值 RSS（缺 `time -v`）；p50/p99（单样本，且 governor=powersave）；Criterion 进程内热面（需 bench profile 构建，本机为省时未跑）；无环 vs 有环回收的分项（脚本面只构造出无环垃圾）；跨语言对照（默认模式本轮未跑，历史 `control-run-2026-11-05` 为旧修订、不可比）；修正后的七域数字（等待验收方小样本）。

## 阶段门槛

**烟样门槛**：七域各至少一项可复跑负载，结果先行验证，失败显式非零，冷热不混，域单位不冒充。**基线门槛**：干净修订 + 同机 + 每域 ≥5 独立进程样本 + 环境记录（OS/CPU/核数/内存/rustc/profile/governor/二进制 sha256/revision 与工作树状态）+ 原始样本保存。**优化／重写准入门槛**：见各域"重写准入（提议）"与上文统计纪律；未达基线门槛的数字只能用于回归排查，不能用于准入裁决。**长期运行门槛**：固定负载与观察窗口下存活单元趋稳、关闭后按 owner 合同释放（`gc_sweep` 的搅动稳态是它的 CLI 近似）；具体堆上限与延迟目标在可信基线后按 profile 制定，不预承诺"比某语言快几倍"。

## 实施入口

具体切片按[路线图](roadmap.md)与[当前里程碑](current.md)选择；历史测量留在 git 历史（`5f84d33` 及之前）与 [`benchmarks/history/`](../../benchmarks/history/README.md)，保持原文、不与本页数字比较。

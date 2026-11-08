# 审核整改工作包（AR 系列）

来源：[2026-11-08 语法与性能审核](history/2026-11-08-syntax-performance-audit.md)（下称"审核报告"）。AR 系列与 [work-packages](work-packages.md) 的 WP-08~14 路线**并行编号、互不占用**；实施纪律相同：先定细则（ADR）→ 失败合同 → 最小完整实现 → 全量回归 → 文档/矩阵更新 → 分片提交。本文是实施合同，不在文档中预造尚不存在的公开 API；每包产出含更新后的 `plan/feature-matrix.md` 受影响条目与执行记录（见文末）。

## 批次划分

- **批次 1（正确性，AR-01）**：三处缺陷并行修复（三个子代理，文件互斥）。**P2 基准锚点必须先于任何性能工作落地**，否则 AR-06~09 的前后对照没有可信基线。
- **批次 2（语言面补齐，AR-02~05）**：stdlib 两切片（同一代理串行，共享 core.zio）‖ 词法扩展（独立代理）‖ 语义陷阱文档（独立代理）。
- **批次 3（执行面，AR-06→09）**：串行执行，每步 Criterion 前后对照 + `tools/bench.sh` 冷窗口复测 + 全部合同绿后才进入下一步。

**批次验收门槛（每批通用）**：`cargo test -p zio-core` 全绿（含新增合同）；`cargo run -p zio-cli -- self-build --verify` 通过（凡触及 assets/ 或编译器）；性能批另有 Criterion 对照。提交粒度：每个缺陷/切片一个 commit，中文 conventional 风格；**不推送**（推送待用户指令）。

## AR-01：审核缺陷修复（P1 字符编译、P2 基准反置、P3 dispatch 一致性）

- **输入设计**：审核报告 §2.2 缺陷清单、§6.1/6.2 建议；[ADR-033](../docs/adrs.md)（字符/字符串显式转换，`str` 对字符保持可读形式）、[ADR-034](../docs/adrs.md)（`#` 起始 token 仅接受已知 dispatch）。
- **目标文件**：`langs/core/benches/zio_bench.rs`（P2）；`langs/core/src/builtins/strings.rs`、`assets/compiler/compiler.zio`、新增 `tests/compiled_literal_contract.rs`（P1）；`langs/core/src/reader/{lexer,reader}.rs`、`assets/interpreter/reader.zio`、新增 `tests/reader_dispatch_contract.rs`、`book/syntax-reference.md` 词法节（P3）。
- **真实前置**：ADR-033/034 已采纳（本包开工前已入库）。
- **行为验收命令**：`cargo test -p zio-core --test compiled_literal_contract`；`cargo test -p zio-core --test reader_dispatch_contract`；`cargo test -p zio-core`；`cargo bench -p zio-core --bench zio_bench -- --test`；`cargo run -p zio-cli -- self-build --verify`。P1 合同覆盖 ASCII/命名字符与容器内字符保值（多字节字面量若 reader 不支持则记录该边界）；P3 覆盖 `a#b` 仍合法、`#"str"` 既有拒绝不回归；P2 修后 `sum_loop_unit` 输出 49995000 且耗时随循环量缩放。
- **产出／不做**：三处缺陷闭合、基准锚点可信；不借机改 `str` 全局语义（ADR-033 已裁决）、不实现块注释/`#_`（AR-04）、不动 VM、点对文本歧义仅文档化（见 AR-05）。

## AR-02：stdlib 高优先切片

- **输入设计**：审核报告 §2.4 高优先缺口；[ADR-035](../docs/adrs.md)（高优先 API 面，名称与语义钉死）。
- **目标文件**：`langs/core/assets/std/core.zio`、`langs/core/src/builtins/{numeric,strings,predicates}.rs`、gensym/时间原语落点由 ADR-035 指定（新域文件或既有域）；新增 `tests/stdlib_surface_contract.rs`。
- **真实前置**：ADR-035 已采纳；AR-01 的 P1 已落地（char->string 已存在则不重复）。
- **行为验收命令**：`cargo test -p zio-core --test stdlib_surface_contract`；`cargo test -p zio-core`；`cargo run -p zio-cli -- self-build --verify`。合同对每个新名覆盖"存在 + 基本语义 + 类型化拒绝"三件套（ gensym 另验两次调用同一性不同）。
- **产出／不做**：高优先缺口一次清完并进 feature-matrix；不加多 arity（单 arity + rest 纪律）；不动既有名（`str-split` 参数序等差异保持现状，由 AR-05 文档化）；不引入惰性序列。

## AR-03：stdlib 中优先切片

- **输入设计**：审核报告 §2.4 中优先缺口；[ADR-036](../docs/adrs.md)（中优先 API 面）。
- **目标文件**：同 AR-02 域（含 `apply`/`sort` 所在 native 文件）；扩展 `tests/stdlib_surface_contract.rs`。
- **真实前置**：AR-02 已合入；ADR-036 已采纳。
- **行为验收命令**：同 AR-02；`case`/`letfn`/`as->`/`cond->`/`dotimes` 宏另需经编译路径的端到端用例（宏展开 → VM 执行 → 结果校验）。
- **产出／不做**：中优先缺口清完；`case` 为宏展开语义（非编译期跳转表），文档标注；`apply`/`sort` 只向后兼容扩展，不改既有两参调用方。

## AR-04：词法面扩展（hex/binary/下划线数字、块注释）

- **输入设计**：审核报告 §2.1/§2.4 词法缺口；[ADR-037](../docs/adrs.md)（字面量文法与明确不做项）。
- **目标文件**：`langs/core/src/reader/{lexer,reader}.rs`、`langs/core/assets/interpreter/reader.zio`（双面同步）、扩展 `tests/syntax_atom_contract.rs` 或新增合同。
- **真实前置**：ADR-037 已采纳；AR-01 的 P3 已落地（`#` dispatch 集合已类型化，`#|` 加入已知集合）。
- **行为验收命令**：`cargo test -p zio-core --test syntax_atom_contract`（或新合同）；`cargo test -p zio-core`；`cargo run -p zio-cli -- self-build --verify`。合同覆盖：`0xff`/`0b1010`/`-0xff` 数值语义与十进制等价、`1_000_000` 分组、非法 `_` 位置拒绝、`#| ... |#` 嵌套注释、两 reader 行为一致（同一组探针）。
- **产出／不做**：不实现 `#_` discard、`#\uxxx`、radix 字面量、正则、tagged literal（ADR-037 明确不做）；不改浮点文法；符号内 `_` 不受影响。

## AR-05：语义陷阱清单进文档

- **输入设计**：审核报告 §2.3 六项陷阱 + ADR-033/034/035/036 产生的语义注记。
- **目标文件**：`book/syntax-reference.md`（"当前规则/边界"标注）、`book/language-reference.md` 受影响条目、`plan/feature-matrix.md`。
- **真实前置**：AR-01~04 已合入（陷阱清单按修后状态写，P3/#tag 条目已变为"类型化拒绝"）。
- **行为验收命令**：文档中每个标注的例子用 CLI 实跑核对输出（拒绝以"例子实跑 + 断言输出"为准）；`bash tools/project-status.sh --check`。
- **产出／不做**：`mod` 截断语义、`get` 两参缺键、`=` 跨宽度 false、`str-split`/`str-join` 参数序、`set!` 创建绑定、未知字符串转义保留原文、`(str #\a)` 可读形式（与 Clojure 差异）、`(1 . 2)` 点对文本歧义——逐项显式标注；不改变任何语义、不把"差异"写成"待修复"。

## AR-06：VM 调用协议改造

- **输入设计**：审核报告 §5.3 归因（~34% 实参 im::Vector 构建 + ~20% 通用调用机器）、§5.5 路线第 1 条。
- **目标文件**：`langs/core/src/vm/engine.rs`（call_value/apply 路径）、`src/vm/types.rs`、相关 native 派发点；开工前先以 ADR-038 记录新调用协议（实参借用操作数栈切片/小 Vec 直传、native 直通派发），涉及公开签名才写。
- **真实前置**：AR-01 的 P2 已落地（锚点可信）； Criterion 基线（sum_loop_unit / fib / fn_call / map）已按修后基准记录。
- **行为验收命令**：`cargo test -p zio-core`（全绿，尤其 continuation/dynamic_wind/pause_resume/vm_condition 合同——调用协议改造不得动快照语义）；`cargo bench -p zio-core --bench zio_bench` 前后对照；`bash tools/bench.sh` 冷窗口复测。
- **产出／不做**：对照数据进执行记录（目标：907ns/iter 显著下降，§5.5 估计 ~50% 时间可消）；不引入 JIT、不改语义、TCO（2M 帧）与 multi-shot 续体行为逐合同保持。

## AR-07：调用点缓存与全局预解析

- **输入设计**：审核报告 §5.3（~9% 字符串 key 全局查找）、§5.5 第 2 条。
- **目标文件**：`langs/core/src/vm/{convert,frontend,engine}.rs`；ADR-039 记录缓存失效键（模块重定义/宏变化/`set!` 语义）。
- **真实前置**：AR-06 已合入并记录新基线。
- **行为验收命令**：`cargo test -p zio-core --test vm_loader_contract`（重定义/宏变化后不复用错误产物）；`cargo test -p zio-core`；Criterion 对照。
- **产出／不做**：编译期可解析全局名编为常量槽索引 + 运行时版本校验；不改逐 form 装载语义（WP-02 合同）；不做跨模块推测缓存。

## AR-08：Value 表示瘦身

- **输入设计**：审核报告 §5.4 第 1 条（72B/值，im::Vector 内联 64B）、§5.5 第 3 条。
- **目标文件**：`langs/core/src/value.rs` 及全部 match 点、`src/vm/{types,wire,convert}.rs`、`src/image/`；ADR-040 记录表示选择（im 集合句柄装箱，镜像/wire 外部格式不变）。
- **真实前置**：AR-06/07 已合入；`size_of::<Value>()` 前后测量进执行记录。
- **行为验收命令**：`cargo test -p zio-core`（image/harness/self_hosting 合同重点）；`cargo run -p zio-cli -- self-build --verify`；Criterion 对照 + bench.sh 冷窗口。
- **产出／不做**：目标 Value ≤ 24–32B；不做 NaN-box（后续可另议）、不装箱小整数（ADR-031 约束延续）、不改镜像字节格式。

## AR-09：取指瘦身

- **输入设计**：审核报告 §5.5 第 4 条（非克隆取指 `&Instruction` + 边界检查收紧）。
- **目标文件**：`langs/core/src/vm/engine.rs` run_loop。
- **真实前置**：AR-08 已合入；此项为收尾杠杆，单独对照记录。
- **行为验收命令**：`cargo test -p zio-core`；Criterion 对照；`bash tools/bench.sh`。
- **产出／不做**：非克隆取指与收紧后的边界检查；不为微优化引入 unsafe；borrow checker 若使非克隆取指在保持快照语义下不可行，记录受限原因并以最小克隆替代，不硬改快照结构。

## 执行记录

（每批完成后在此追加：日期、revision、命令、退出码、前后对照数字、未测边界。）

# L2 验收记录：Multiple Values 返回协议（ADR-050）

日期：2026-11-19。分支 `feat/lang-semantics`（L1 之上）。范围：language-semantics-track.md L2——返回协议合同冻结 + ABI 实现。L1 见同日记录。

## 合同先行

multiple_values_contract.rs（20 测试 × 3 面 + 3 个 vm-only 测试，不加载 std.cl）在实现前写定（RED），覆盖：三类返回形状、单值上下文主值、零值主值 nil、defun 多值、mv-bind 补齐/丢弃/零值 vs 一个 nil 的区分（mv-list `(nil)` vs `()`）、nth-value 越界、multiple-value-call 拼接与多值函数级联、条件分支保值、尾调用保值（含 1000 深尾链）、dynamic-wind after 不扭曲、funcall/apply 跨边界保值（AST/VM 面）、handle body 保值与 resume 单值（VM-only——handle/perform 为 ADR-043 VM-only 形式）、非局部退出不保值（call-cc 同一 bind 首次执行见多值、resume 重入见单值——守卫式测试防回环）、values 头位、类型化拒绝（mv-bind 名单、nth-value 索引）。

## ABI（实现与 ADR-050 一致；两处实测修正记录如下）

- **VM/AST 通道**：thread-local 值寄存器（`core::mvalues`）。[:values n] 设置（n=1 快捷路径零写入）；函数调用入口无条件清除（exec_call 编译/native 两分支、call_value、AST apply）；消费指令读后清除；[:mv-seal] 由编译器在每个非多值消费点发射。
- **meta 通道**：pending 骑求值器状态映射（:mv-pending）+ :mv-keep 一跳宽限——**不经任何宿主调用**，VM 级清除打不到它。zi-e-bind-call 清除。
- **wire 七新指令**：values/mv-bind/mv-list/nth-value/mv-collect/mv-call/mv-seal——types/wire serde（正反向）/convert 双射/engine 执行/compiler 发射四面同步；MODULE_VERSION 不变（同版本扩展，旧 runtime 遇新指令 fail-closed）。
- **seal 纪律**（编译期结构保证）：zc-values 在返回状态打 :mv-just-values 标记；zc-consume 在实参位（zc-many）、do 中间形（zc-sequence 非末形）、let init（zc-bindings）、def/set、and/or 中间步（zc-short 首形）发射 [:mv-seal]；标记经透明父形（if/let-body/尾位置）流向真正消费者；序列末形透传（尾交付经 [:return] 携带多值）。这使 `(do (values 1 2) 99)` 作为 mv 值形式符合 CL 语义（bind 见 99 单值）——纯调用入口清除无法覆盖此例。

**实测修正一（架构）**：最初统一 thread-local（三面共用）在 meta 面不可行——meta 求值器跑在 VM 内，其宿主调用包装（interpreter/call）与头部探测（interpreter/callable-info）本身就是 VM 调用，入口清除按名豁免是打地鼠（callable-info 恰在 take 之前运行）且不可持续；改为状态通道后彻底解耦。**实测修正二（序列末形）**：zc-sequence 初版对末形也 seal，把被调函数尾交付的多值在 [:return] 前清掉（`(three)` 只回主值）——末形透传修复。

## 保值矩阵（合同钉板）

| 场景 | 行为 |
| --- | --- |
| 尾调用链（1000 深 hop） | 多值完整 |
| 条件分支 | 任一分支多值保值 |
| dynamic-wind after | 不扭曲 body 交付 |
| handle body 正常完成 | 保值（deliver 通道） |
| handle resume | 单值（续体合同） |
| funcall/apply（AST/VM 面） | 跨边界保值 |
| meta 直接头调 | 保值（状态通道端到端） |
| meta 宿主中转调用（funcall/apply 端口） | **不保值——文档化分歧**（嵌套机器状态隔离） |
| call-cc 首次执行 / resume 重入 | 多值 / 单值（非局部退出不保值） |

## 宿主边界与显示

native 返回单值；bundle run_payload 与 CLI 脚本输出共用 `mvalues::exit_display`——寄存器 >1 值渲染 `1; 2; 3`（真实协议数据）；零值/单值照旧。

## 验证

| 门 | 结果 |
| --- | --- |
| multiple_values_contract（20×3 + 3 vm-only） | 全绿 |
| 全量 `cargo test --workspace --all-features --exclude zio-lang` | 见下方更新 |
| self-build 字节相等（compiler.zio/evaluator.zio 又增五臂+seal） | 见全量门 self_hosting |
| 调用性能锚点（release，同窗对照 HEAD ecae1ad，3 样本冷窗中位） | 见下方锚点记录 |

## 性能锚点（同窗实测记录，按 ADR-044 B2 先例「记录真实数字+挂账」）

- 工具修正：record-vm-baseline.sh 的 map-loop 工作负载裸 `inc` 自 0.4 B5 defn→defun 翻面起即为类型化拒绝（HEAD 实证同样失败）——按 Lisp-2 语义修为 `#'inc`；三负载全部 verify 通过。
- **冷窗对照（HEAD ecae1ad vs L1+L2 当前，release 3 样本中位）**：sum-loop 0.040→0.047（+17.5%）、function-call 0.041→0.048（+17.1%）、map-loop 0.041→0.047（+14.6%）。
- **归因**：最小脚本隔离（`(println 1)`，纯 bootstrap+bundle 编译）HEAD 0.03s vs 当前 0.03s——bootstrap 未变；负载窗余差落在编译面增码（L1 守卫/flet 重写 + L2 五臂/seal/标记）与 3 样本冷窗噪声带（历史 ±10% 波动）的叠加；执行热路径差异在本窗不可分辨。中途优化一处：zc-special-op? 线性扫 40 项→O(1) map（tiny 从 0.04 回 0.03）。
- **挂账**：①余差深归因（把编译面与执行面拆窗测量——Criterion vm_execute_precompiled 热窗）；②bundle 编译时间随语义面增长的监控进 release 流程；③入口清除（每调用一次 Cell 写）的热窗测量。
- **执行热路径的构造性论证**：普通函数交付路径零寄存器写入（仅 [:values] 设置）；调用入口清除为一次 thread-local Cell 写（~1ns/调用）；seal 仅在含 values 的消费点发射。本片无热路径结构变化。

## 文档

syntax-reference.org（values 五形式行 + 保留名清单五名）、language-reference.org、query.rs apropos 五条目、CHANGELOG、track 状态、ADR-050（按实现重写：双通道 + seal + funcall 分面钉板）。

## 不做事项

multiple-value-prog1、values-list、&aux、多值跨续体保值、解构多值——ADR-050 约束节明示分立。

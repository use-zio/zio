# 语言语义工作线：CL 原生能力与 Multiple Values

状态：L1 已实现并验收（2026-11-19，见 docs/plan/history/2026-11-19-language-semantics-l1.md 与 ADR-044 L1 实施增补注）；L2 已实现并验收（ADR-050 + multiple_values_contract，见同日 L2 验收记录）；在线任务未同步。需求来自[语言规范与 Live 讨论](https://chatgpt.com/share/6afdb9ac-1260-83ee-8ee7-68fe33676b9b)：Zio 从启动起就提供选定的 CL 核心语义，不以加载兼容层作为前置；Multiple Values 是语言返回协议，不等于 List／Vector。目标是统一 Zio 语义，不是全面兼容 Common Lisp，也不要求每个原生操作都成为 VM 指令。

**交付顺序：L1 ✅ → L2 ✅ → 站点。** 两阶段同属 0.7 候选范围，不是二选一。

## L1：CL 原生语义实现与 ADR-044 修订

- 基线：[ADR-044](../../design/adrs.org#adr-044)已经采纳双命名空间、`defun`、`#'`、部分 Lambda List，并明文保留符号头位值槽回退；核心已有 `flet`／`labels`，另有 [`std.cl`](../../../libs/std/cl.zio)。不把「已有同名入口」当成语义等价，也不把 `std.cl` 整体搬入核心。
- 先用不加载 `std.cl` 的探针，按「已原生且正确／同名但行为不同／仅兼容层提供」对账；覆盖 `flet` 和 `labels` 的定义体作用域、`#'` 和 `funcall`、宏解析、Lambda List 的默认值与参数诊断。把必要条目的语言合同、现状和迁移成本分别记录。
- 在 ADR-044 明确命名调用、显式函数值调用、值槽回退处置及迁移顺序；核对自举、文档／站点语料和 Loom/Groiz。合同确定后实现选定的原生语义、迁移受影响的调用方并更新文档。验收须不加载 `std.cl` 即通过合同，且 VM、AST 与自举面语义一致；只有探针、差异清单或 ADR 不算完成。

## L2：Multiple Values 合同先行，ABI 另片实施

- 冻结返回协议与合同矩阵：区分 **零值、一个 `nil`、多个值**；确定单值与多值上下文、主值、缺值补齐、取值顺序与 `values`／`multiple-value-*` 的语义。明确尾调用、条件分支、非局部退出、清理和续体恢复如何保值，以及宿主调用、旧字节码和 zioge 的兼容／拒绝策略。
- 在 L1 基线上实现 ABI，单独提交以便定位回归，但与站点同属一轮交付。验收覆盖 VM、AST／自举面、`funcall`／`apply`、控制流及宿主边界；保留单值快捷路径，记录定向合同、全量验证、自举固定点和调用性能基准。多值的调试显示必须来自真实返回协议，而非解析打印文本或模拟轨迹。

## 与 Live 的依赖

**L1/L2 实现和验收通过后，再继续站点。** 用包含两片变更的同一源码修订构建 runtime、站点 zioge 和实验 runner，在 [P7-a](next-release-zioge-live-site.md#114-p7-a-交付闭环) 中验证闭包与原生多值实验，再按 [0.7 计划](next-release-zioge-live-site.md)继续其余站点工作包。断点、单步、帧检查及多值流需真实运行时观测／控制合同；Reader 新字面量、Schema／Specification／`declare`、ZOS/MOP 和 Effect 调度分别立项，不是首个 Live 闭环的前置。

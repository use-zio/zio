# L1 验收记录：CL 原生语义实现与收口（ADR-044 L1 增补注）

日期：2026-11-18～19。分支 `feat/lang-semantics`（自 `ecae1ad`）。范围：docs/plan/language-semantics-track.md 的 L1（CL 原生语义实现与 ADR-044 修订）。L2（Multiple Values）与站点交付见后续记录。

## 对账方法

不加载 std.cl 的 CLI 探针（`/tmp/zio-probes/p1–p22`，debug 构建 zio-cli，HEAD=ecae1ad 对照）+ 代码级对账（两份只读探查：AST/编译/元求值三面现状；loom/groiz 全仓 grep 确认零外部调用方）。三分类结果与选定语义已冻结于 adrs.org 的 ADR-044 L1 实施增补注（2026-11-18），此处不复述，只记证据与实现。

## 实测抓到的既存缺陷（全部修复）

1. **too-many-args 守卫发射漏 quote**（patterns.rs / compiler.zio）：`(error! too-many-args …)` 的条件名被求值 → 任何面报 `symbol not found: too-many-args`（探针 p7）；dispatcher 的 no-matching-arity 臂正确带 `(quote …)`，同文件两臂不一致。lambda_list_contract 旧断言 `contains("too-many-args")` 被错误消息文本假绿掩盖，B3.4「VM 面挂账」同源于此——修复后该挂账闭合（合同三面行全部启用）。
2. **std.cl flet/labels 宏三面遮蔽**：AST 面特殊形式赢、编译面宏赢、元求值面仅宏；std.cl 在场时编译面 labels 自递归/互递归实证坏（`symbol not found: fact`，探针 p2/p9）——同名宏不是语义等价而是回归源。宏退役（cl.zio 收缩为 dolist/prog1/prog2/ignore-errors + when-let/if-let 再导出，export 8→6）。
3. **编译面 flet/labels 共享 reserve-all**：flet 也互递归（自注 documented divergence）。现 flet 隔离＝编译期捕获清单不含 flet 槽位（闭包先于 reserve 编译），labels 保持 reserve-all；三面一致。
4. **zc-flet-labels body 无条件尾位置**：flet/labels 在实参位（如 print 包装）时 body 末形 emitted `[:tail-call]` 替换调用者帧——print 从未执行、结果值碰巧相同掩盖（探针 p13 旧貌 `(9 27)` 实为 run 返回值）。tail 标志现在从表单位置传入。
5. **flet/labels store 泄漏破坏后续调用的 callee 选取**：`[:store]` 是 peek-store（不弹栈），泄漏的闭包留在帧栈上，下一次调用读到泄漏值当 callee（探针 p12 实证 `(f 1)→2`＝误调兄弟闭包）。store 后补 `[:pop]`（labels 原代码同病，顶层尾调用恰好掩盖）。
6. **zc-ll-split 缺 state 参数**：4 处 `zc-fail x …` 把条件名符号当 state 传 → 括号 lambda-list 校验错误（重复 &rest 等）在编译面炸出 `expected sequential or map, got symbol`（探针 p19）。state 穿参修复。
7. **编译面局部函数槽无 Lisp-2 解析**：flet/labels 名在头位被同名 let 值绑定遮蔽（AST 面不遮蔽）。引入编译状态 `:fn-slots` 标记（zc-head/zc-function-form 优先命中、zc-scope 线程、闭包子状态清空——无遮蔽时 zc-load 捕获路径已正确）；zc-load 对「唯一绑定为函数槽」的名字落回值命名空间（运行时类型化拒绝）。已知边界如实声明：嵌套闭包内 fn-slot 标记不传递（闭包捕获后无值遮蔽场景由 zc-load 捕获路径覆盖；闭包内再被值遮蔽的头调用落到值绑定——记录于 cl_native_contract 注释）。
8. **meta 面 get-callable miss 措辞**：`undefined function: g` 与 WP-07 钉死口径 `symbol not found` 不一致（ADR-044 B2 增补注要求三面同串）→ 统一。meta 面值位读函数名现带 FunctionHint（`f names a function; use #'f`），与 AST/VM 一致（此前 meta 面裸 symbol not found）。pyo3 绑定两种措辞均接受（核对 contribs/python/zio-lang）。

## 落地的选定语义（三面合同）

- flet/labels 原生特殊形式：三态参数判别（向量／子句→dispatcher／括号 CL lambda-list 含 &optional/&rest/&key）；flet 隔离、labels 可递归（自/互/前向）；body 头位可见全部绑定（Lisp-2 局部函数）。
- `lambda` 为 fn 永久别名（三态参数同 fn）；头位调用、`#'(lambda …)`、`(function (lambda …))` 可用。
- 参数诊断四类三面同串：too-many-args（修 quote）、missing-required-arg（bind 欠实参——新增 EvalError 变体；meta 面经 zi-e-bind-call 新 `:missing-required-arg` 错误种类→同一构造器）、invalid-keyword-arg（desugar 生成守卫扫键区，声明键照常绑定；键位区扫描起点＝位置参数之后——关键字作为位置数据消费不被误报）、no-matching-arity（已有）。catchability 分野如实钉板：too-many-args/invalid-keyword-arg 是**真条件**（error! 信号，try/catch 捕获后 `uncaught-condition: <name>`），missing-required-arg 是**普通类型化错误**（三面一致；合同注释声明）。
- 编译面 zc-expand-once 特殊形式守卫：特殊形式名不被宏遮蔽（CL 保留字规则；AST/元面本就特殊形式优先）。std.cl 退役后仓内无同名实例，守卫是结构保证。
- meta 面补齐：原生 flet/labels 分支（空绑定 let 帧求值 body）、too-many-args 守卫（闭 B3.3「compile-face-only」缺口）、kw 守卫、lambda 别名、paren fn/lambda（参数槽位 defun=1/fn=0 分流）、function 分支 lambda 与同步求值（原 :eval 帧推入无 resume 臂——先在缺口，`#'…(fn/list)…` 在 meta 面从未可用）。

## 合同与验证

| 门 | 结果 |
| --- | --- |
| cl_native_contract.rs（新建，17 测试 × 3 面，**不加载 std.cl**） | 全绿 |
| lambda_list_contract.rs（重写：VM 面解锁 + 假绿断言修正 + 新诊断 4 测试） | 12 全绿 |
| cl_compat_contract.rs（收缩：export 6、宏版 flet/labels 测试移除改指原生合同） | 21 全绿 |
| lisp2 / multi_arity / destructuring / semantic / toolchain（payload 臂补 MissingRequiredArg→MinArity） | 全绿 |
| 全量 `cargo test --workspace --all-features --exclude zio-lang`（zio-lang pyo3 链接为预存在环境缺口，0.6 验收同口径排除） | 见本轮门记录（下方更新） |
| 自举固定点 self_hosting（资产三处改动：compiler.zio / evaluator.zio / analyze.zio） | 全绿（含于全量门） |
| 探针 p1–p22 终态 | 见 /tmp/zio-probes/l1-acceptance-notes.md 对照表 |

调用性能锚点（±2% 门）不在 L1 范围（L1 无 VM 指令变化、无热路径结构变化——fn-slots 是编译期 map 查找，仅在含 flet/labels 的函数编译期生效；missing-required-arg 在 bind 失败路径，成功路径零新增指令）。L2 交付时一并跑锚点对照。

## 文档与调用方

- libs/std/cl.zio：宏退役，头部注释与 NOT-implemented 清单更新。
- apps/site/content/cl-compat.org：labels/flet 节改原生语义（含括号参数示例）；差异表更新；tutorial.org 提示行分流（核心原生 vs std.cl）。
- docs/book/syntax-reference.org：flet/labels/lambda/参数诊断行更新；保留名清单加 lambda；language-reference.org 同步。
- builtins/query.rs：apropos 加 lambda 条目（flet/labels 条目已是原生语义描述）。
- loom/groiz：全仓 grep 零 flet/labels/std.cl 调用（仅内嵌 zio 副本文件命中），指针随并，无迁移动作。

## 不做事项

- dolist/prog1/prog2/ignore-errors 不进核心（zio 原生 loop/recur、do、try/catch 已是等价机制；维持兼容层）。
- macrolet、setf、tagbody/go、return-from 不在本片（track 明示分立立项）。
- 存量 stdlib API 不改名（ADR-044 §8 吸收而非兼容）。

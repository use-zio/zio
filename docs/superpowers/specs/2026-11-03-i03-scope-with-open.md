# I03 规格：结构化资源（Scope、with-open 与关闭失败次序）

日期：2026-11-03。状态：**已采纳并实现（with-open 递归展开为 unwind-protect 管线 + port-close 默认 finalizer；显式 Scope 注册表未含本批——首批登记对象是 Port，随句柄型资源落地）。**

关联：[I02 协议](2026-11-03-i02-byte-text-protocol.md)（句柄型 Port 是 Scope 的首批登记对象）· [I01 组合规格](2026-11-03-i01-capability-composition.md) · [条件系统合同](2026-10-16-zio-condition-restart-contract.md)（cleanup 基线）· [IO 评审](2026-11-02-composable-io-review.md) §5。

## 1. 问题与基线

清理必须跨正常返回、非局部转移和失败保持一致；这条合同今天的载体是 `unwind-protect`（已采纳）：清理由内向外、清理失败不覆盖原错误（"original …; during cleanup: …"）、restart 转移仍走清理。语料：`examples/corpus/errors-cleanup.zio`。

Scope 与 `unwind-protect` 的分工：**unwind-protect 管一段代码的退出路径；Scope 管一组已登记外部资源的 owner 与关闭时机**——资源获取成功才登记、可先于词法块结束被显式关闭、重复关闭可观察但不重复释放。GC 判堆对象死活，与 Scope 互补（IO 评审 §5；R01 基线实测环滞留与本规格无关）。

## 2. Scope 合同（待采纳）

1. **登记**：资源在获取成功后进入当前 Scope；获取失败不登记、无 finalizer。
2. **关闭次序**：Scope 退出时按登记的**逆序**执行 finalizer；与 `unwind-protect` 同一退出管线（正常/错误/restart 转移/cancel 一致）。
3. **错误并存**：主体错误优先保留；多个 finalizer 失败时首个错误附随（沿用 unwind-protect 的 "during cleanup" 语义，扩展为多失败链）。宏不得改写原错误。
4. **重复关闭**：显式二次 close 返回可观察的"已关闭"状态，不重复释放底层资源。
5. **关闭后使用**：已关闭资源上的操作按名拒绝（stale handle），不冒充成功——与 FFI 句柄的跨引擎拒绝同一风格。
6. **取消路径**：Scope 关闭时先停止接收、再按政策取消子任务并等待、再清理——完整顺序依赖 A01；在 Task 落地前，本条只约束同步路径，取消验收联合 A01 补齐。
7. **权限**：Scope 不授予任何能力；登记的资源只能来自调用者已获授权的操作（I01 §2.6）。

## 3. 语言便利层（候选语法，采纳时冻结展开）

```zio
;; 候选形状：资源在块结束（含异常退出）时按逆序关闭
(with-open [p (open-bytes path)]    ; Port 句柄（I02 后续切片）
  (read-bytes* p 0 64))

;; 候选形状：显式 owner，允许提前关闭与重复关闭观察
(let [s (make-scope)]
  (def p (scope-open s (open-bytes path)))
  (scope-close s))                  ; 幂等；返回关闭报告
```

要求：展开必须走 unwind-protect 管线（不新增第二套退出机制）；`with-open` 的绑定只在块内；宏不吞错误、不改写错误类别。**当前代码库中不存在这些形式**——任何示例在采纳前都不可运行。

## 4. 首批实现切片（采纳后）

1. core 增加 Scope 注册表与 `scope-close` 的同步路径；finalizer 是语言函数值，关闭时带资源句柄调用。
2. 首批登记对象：**句柄型 byte Port**（I02 §5.2 的独立规格落地后）——文件端点本身无句柄，不适用 Scope；FFI JS 引擎句柄的 scope 化与 F01 对齐。
3. 语料：正常/异常/逆序/重复关闭/关闭后使用五组，AST/VM 两面同语料；复用 `errors-cleanup.zio` 的观察风格。

## 5. 不在本规格决定的事

- 异步取消与 Scope 的完整退出顺序（A01）；
- 跨线程资源移交（A01 的可传输值子集）；
- Scope 与镜像恢复的交互（恢复的上下文重建资源需宿主 grant，沿用 M02 合同）。

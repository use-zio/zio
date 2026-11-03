# A01 规格：Task、取消与创建时权限快照（提案）

日期：2026-11-03。状态：**合同已采纳（实现未开始——等 I03 显式 Scope 注册表与 R01 阶段 2）；Task 在当前代码库中不存在**（`future-call` 是同步占位，ADR-012；harness 有预算/deadline/协作取消检查点，合同见 [harness 规格](2026-10-16-zio-execution-harness-contract.md)）。

关联：[I03 Scope 规格](2026-11-03-i03-scope-with-open.md)（退出顺序联合）· [R01 基线](2026-11-03-r01-roots-baseline.md)（roots/owner 前置）· [架构评审](../../language-ecosystem-review.md) §B8。

## 1. 前置事实（源码可见）

- `Value` 因 `Rc<RefCell<BindingCell>>`（VM 闭包捕获）与 `Arc<Env>` 而 **!Send/!Sync**；任意闭包直接扔线程池不可作为默认方案（ADR-014：线程绑定 VM 阶段，AST 单线程）。
- harness 的取消是**协作式**：cancel token 在 fuel 检查点被轮询；永不返回到检查点的 native 调用不可抢占（合同 §9 明示）。
- MCP 宿主每会话一线程，是宿主装配事实，不是语言 Task。

## 2. Task 合同（待采纳）

1. **状态机**：`pending → running → (done | failed | cancelled)`；terminal 状态不可再转移。`await`/`join` 的区别（可重复等待 vs 一次性）在实现规格中二选一并写进 reference。
2. **创建时快照**：Task 创建时捕获 (a) 受限能力视图（I01 §2.4 派生收窄），(b) 取消令牌链，(c) owner Scope。父级在此之后扩权**不**影响子任务。
3. **可传输值子集**：跨 Task 只传可编码值（纯数据：nil/bool/数/串/关键字/向量/映射/Buffer 副本）；函数、Env、对象、句柄按名拒绝。编码/复制成本是合同的一部分，不做零拷贝承诺。
4. **隔离执行**：首批调度模型是**每 Task 一个隔离 VM/引擎实例**（消息复制），不是共享堆线程池；阻塞 native 调用的取消限制单列（沿用 harness §9 的措辞，不得宣称 evented）。
5. **取消传播**：取消父 Scope → 停止接收 → 取消子 Task（协作检查点）→ 等待退出 → 资源清理（I03 §2.6 的顺序）。等待中的 Task 可被取消；已 terminal 的 Task 对取消无反应但查询返回其终态。
6. **错误传播**：子 Task 失败的 condition 类别与载荷保留传给 `await`；未等待的失败 Task 不炸父作用域（显式查询，不隐式 panic）。
7. **脱离**：不允许脱离 owner Scope 的"火后不理"默认；需要时显式 `detach`，此时资源归属移交宿主级 Scope 并在会话关闭时清理。

## 3. 与既有合同的边界

- 不重做 harness：harness 管**单次运行的预算/取消**；Task 管**并发单元的生命周期**。Task 运行一个子运行时复用 harness 合同。
- 不把宿主线程/MCP 会话冒充 Task 证据。
- `future-call`/`promise`/`chan` 的现同步语义不变，直到采纳的新原语落地并迁移调用者（clean cutover，不留双语义）。

## 4. 验收要求（采纳后）

| 场景 | 预期 |
| --- | --- |
| 子任务越权 | 创建时快照外的能力按名拒绝 |
| 父扩权后子任务 | 不获得新能力 |
| 等待中取消 | 子任务在检查点停、返回 cancelled、清理完成 |
| 阻塞 native 中的取消 | 不可抢占被单列声明，超时政策明确 |
| 跨 Task 传函数/句柄 | 按名拒绝，不静默复制或共享 |
| Scope 关闭后子任务 | 不再访问已释放资源（I03 联合验收） |
| 长循环子任务 RSS | 隔离实例退出后归还（对照 R01 基线斜率） |

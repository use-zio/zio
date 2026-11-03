# I01 规格：组合式能力合同（现状映射与组合语义）

日期：2026-11-03。状态：**Proposal / I01 工作包规格草案，未采纳**。本文固定现状证据并给出一批待采纳的组合规则；宿主授权边界不变——所有规则都只约束"已获授权的能力如何组合"，不新增任何授权来源。

关联：[IO 评审](2026-11-02-composable-io-review.md)（本规格的审计输入）· [路线图](../../ecosystem-roadmap.md) I01 行 · [harness 合同](2026-10-16-zio-execution-harness-contract.md)。

## 1. 现状事实（源码可见，本轮未全量实跑）

源码入口：`langs/core/src/harness.rs`、`langs/core/src/io.rs`。

| 事实 | 锚点 |
| --- | --- |
| 能力是五位位标：`FileRead`、`FileWrite`、`Network`、`ProcessSpawn`、`JsEngine` | harness.rs:63 `enum Capability`；`CapabilitySet` 为 u64 位集 |
| 会话能力在创建时固定：`Session::new(capabilities, defaults)`，运行期不可扩大 | harness.rs:191 |
| `CapabilityEnforcingIoHost` 只门控 FileRead／FileWrite；print/println/read_line/current_dir/file_exists/canonicalize_path/is_directory 透传给底层宿主 | harness.rs:641-708 |
| Network／ProcessSpawn／JsEngine 不在 IoHost 方法表内：Network 无实现，Process 由 native adapter 的 sidecar allowlist 约束（canonical 相等比较），JsEngine 由 `contribs/native/js` 装配约束 | process.rs:354 `start_sidecar`；io.rs |
| IoHost 九个方法全部是文本/整文件语义：String 进出，无 byte、无句柄、无部分读写 | io.rs:13-34 trait |
| 拒绝类别是具名 `capability-denied`（`EvalError::capability_denied`），带能力名 | harness.rs |
| BufferIoHost 是文本内存文件表 + 输入队列 + 输出缓冲，无 byte 端点、无时钟、无 Task | io.rs:164+ |

**调用者映射**（引用枚举，图工具缺失降级为源码检索）：

- `CapabilitySet` 生产者：CLI 装配（`langs/cli`）、MCP 装配（`langs/mcp`）、harness 合同测试。
- `CapabilityEnforcingIoHost` 消费者：`Session::eval/compile/run_image` 的每次运行装配。
- `IoHost` 实现者：`StdIoHost`、`BufferIoHost`、`CapturingIoHost`、`BudgetedIoHost`（包装器）、`CapabilityEnforcingIoHost`（包装器）、WASM 宿主（`langs/core/src/wasm.rs`）、bundle 的 `BundleIoHost`、镜像恢复的 `GrantIoHost`（`langs/cli/src/commands.rs`）。

## 2. 组合规则（本次建议，未采纳）

记宿主授权为 G（trusted host 决定的集合），会话能力 C ⊆ G，语言便利层不得改写 G 或 C。

1. **查询**：能力检查发生在操作边界（进入方法时），先查 C 再委派底层；无能力返回具名 `capability-denied: <Capability>`，不是空结果或 nil。
2. **重复**：同一能力重复授予默认**冲突**——包装器叠两层 `CapabilityEnforcingIoHost` 不改变判定结果（幂等），但装配层应拒绝重复包装并报装配错误；不由实现偶然决定。
3. **替换**：显式替换（新宿主/新能力集）只发生在会话创建时；运行中的会话不接受热替换。替换后的旧句柄随旧会话关闭，不跨会话复用。
4. **移除**：派生会话（未来 Task/嵌套 eval）可只保留子集 C′ ⊆ C；移除不是清零默认——未列出的能力按派生政策决定，政策由 I01 采纳文本固定（建议：默认收窄，即派生必须显式列出保留的能力）。
5. **嵌套恢复**：动态作用域内的临时能力（如 `with-open` 类便利层，属 I03）退出时必须恢复原集合；恢复路径不允许"期间扩权后忘收"。当前无此类便利层，此条为前瞻约束。
6. **越权拒绝**：从派生上下文、宏展开期或候选代码发起的能力请求不得读 ambient 线程状态作为授权源（IO 评审 §3.4）；授权只来自创建时注入的 C。
7. **位门与路径政策分层**：能力位（有/无 FileRead）与路径政策（读哪个根）是两层；位检查在 `CapabilityEnforcingIoHost`，路径政策在各 substrate（GrantIoHost 的 canonical 根、sidecar allowlist 的 canonical 相等）。组合规则不得把两层压成一层：有位无根 = 拒绝，有根无位 = 拒绝。

## 3. 验收要求（采纳后由实现/测试包交付）

| 场景 | 预期 |
| --- | --- |
| 无能力调用 read_file/write_file | `capability-denied: FileRead/FileWrite`，无部分执行 |
| 重复包装同一能力 | 幂等或装配错误（二选一，采纳时定），不静默放行 |
| 位有、根无 | 路径拒绝（具名），非 capability-denied |
| 位无、根有 | capability-denied |
| 会话运行期能力集 | 不可变（类型上不可变即可，不要求运行时检查） |
| 派生上下文越权 | 拒绝并点名来源上下文（Task 交付后补验） |

现状的 1、3、4、7 已由 harness 合同与 bundle/image 合同部分覆盖；2、5、6 等 I03/A01 落地时补语料。

## 4. 与其他包的边界

- byte 端点、EOF/短读语义、UTF-8 政策：见 [I02 协议规格](2026-11-03-i02-byte-text-protocol.md)。
- Scope/finalizer/关闭顺序：I03，以现有 unwind-protect 合同为基线。
- Task 创建时能力快照：A01，消费本规格第 2.4/2.6 条。
- GROIZ launcher 授权：保持不变；本规格不引入任何绕过 launcher grants 的路径。

# 语言地基战役蓝图（批次二 → v0.9 表示层与运行时）

2026-11-29 定调：**先打好语言地基**。裁决准则为「不考虑成本，主要正确性和后续发展」——设计裁决不得以工程量降级方向，成本只进排期。本文件记录批次二之后的完整战役计划：四波结构、B 轨三份互锁 ADR、已冻结的裁决输入、顺序与开工条件。证据纪律沿用 [v0.8-program.md](v0.8-program.md)；已采纳与已落地不得混写。

## 波次总览

| 波 | 名称 | 内容 | 载体 | 状态 |
| --- | --- | --- | --- | --- |
| A | 语义内核（批次二正账） | ADR-069 Set / 062 UninitializedBinding / 065 continuation barrier / 067 future-call 并发 / 068 update-class 事务化 / 072 严格 Lisp-2 / 061 阶段二三 syntax object 卫生层 | [v0.8-program.md 批次二排期表](v0.8-program.md) | 进行中：061/065/067/069/072/080/086 与 ADR-079 G1/G2+capture 已集成并完成定向验证；ADR-062 运行期语义与 ADR-068 update-class 事务化已实现并完成定向验证；警告级诊断待诊断基础设施 |
| B | 表示层三互锁 | B1 值表示（ADR-077）/ B2 GC（ADR-078）/ B3 栈×续体（ADR-079） | 注册 [adrs.org](../design/adrs.org)（五段全文存 [docs/design/drafts/](../design/drafts/)） | 已注册（2026-11-29，状态「已采纳（语义裁决）」） |
| C | 开放与边界 | AMOP 开放（泛型函数开放点）、并发载体收口（ADR-067/ADR-032 载体，不另起炉灶）、CFFI Tier1 | 各自立 ADR（081+） | 进行中：**ADR-081 AMOP 开放已注册并实现**（2026-11-30，「可见即可扩展」定版 + 追加非改写 + 全局可见性条款 + 在途快照固定 + 歧义保留 + 内建 GF 扩展点默认关闭 + 目标解析两形态类型化；合同 `amop_contract.rs` 6/6 三面）；**ADR-082 CFFI Tier1 已注册**（方向=Zio 调 C 库、构建期桥、显式映射集、C 分配对象不由 GC 释放、能力走 Capability、C 回调进 079 invoke 清单）；并发载体收口不另起炉灶（随 ADR-067/032 实现） |
| D | 自描述与合同冻结 | D1 docstring 注释归附制（ADR-080）/ D2 module 合同冻结 / D3 unbound-capability 解耦（0.7 战役九挂账）/ D4 条件类型层级 | D1 注册 [adrs.org](../design/adrs.org)（全文存 drafts）；其余各自立 ADR | 进行中：**ADR-083 module 合同冻结已注册**（两形态两面等价 + 静默失效禁止 + 导出面冻结 + 脚本默认无授权）；**ADR-084 unbound-capability 解耦已注册**（授予机制唯一化 + 统一 fail-closed 口径 + 授权与绑定解耦 + unbound 显式化）；**ADR-085 类型层级与槽协议五态已注册**（动态类型不动 + 判定入口唯一 + 五态读法 + initform/initarg 次序）；D1 已注册并**实现只覆盖 AST 面**（2026-11-30 wasm 探针实测：meta/VM 两面既不归附注释也无 documentation/set-documentation 访问器；合同 `docstring_contract.rs` 只跑 AST 面故未抓到；补齐排进下一批第 0 项，见 09 章 VERIFY-ZOS-2 与 v0.8-program.md 任务汇总） |

候选池（未排期；只有立了 ADR 才进波）：序列协议、数据字面量整包/Schema 体系（0.7 战役八审查挂账）、有限浮点打印格式小 ADR（含 `-0.0` 回读偏差，批次一挂账）。G1/G2 逃逸通路缺口已由 ADR-079 条文 6 收编并在本轮落地，不再留在候选池。

## B 轨互锁合同（三份 ADR 共同遵守，禁止各自为政）

B1/B2/B3 是**一个设计单元**，必须一次裁决。外部复盘文档的结构性错误（表示/GC/栈分头提案）不得重演：

1. **语义模型与表示解耦**：R-VAL-01..10 与三面合同不因表示层改写；表示裁决只改内部承载，用户可见语义不变。
2. **canonical-NaN 不变量**：任何 NaN-boxing 路径上，进入 Value 的 NaN 必须规范化为单一 canonical 位型；指针标签只认精确位型匹配；boxing 边界全列清单（算术结果、reader 字面量、wire/image 反序列化、FFI 进出口、打印与调试路径）；debug 构建断言全开。0x7FF9/7FFA/7FFC/7FFD 落在 quiet-NaN 区，带载荷 NaN 会被误读为指针——这是硬伤不是优化项。
3. **指针宽度现实**：48 位载荷对 aarch64 LVA 52 位 VA 不通用；wasm32 无宿主指针；ESP32 32 位。NaN-boxing 只能是 native-64 优化层；各目标有 repr 政策表，语义面统一。
4. **不可变集合免写屏障**：R-VAL 不可变合同下，GC 写屏障只覆盖可变单元（Env、buffer、update-class 事务单元）。B2 的屏障故事必须引用 B1 的可变性分类，不得另立一套。
5. **栈捕获合同唯一**：ADR-065（跨宿主 barrier、不可重入）与外部提案的 uncloneable 屏障收口为**一份合同**（B3 定稿）。续体一等多值方向（ADR-063 + eval-pipeline：完整 call/cc 一等、可多次调用）不动摇；外部文档 §五/§8.2 的 Move/CoW 状态机不采纳——`take()` 后二次 resume 无物可还原，且连续栈上「捕获零拷贝」不可能（handler 体覆盖捕获区）。正确性基线=捕获即拷贝（O(深度)），O(1) 目标=分段栈，取舍由 B3 凭实测证据裁决。
6. **纤程共享机制**：B2 的 safepoint/rooting 与 B3 的栈捕获是同一套栈管理机制的两个消费方（ADR-067 fiber park；deref park 与 pause_resume 口径一致）。

## 已冻结的裁决输入（2026-11-29 审查）

- 事实基线：10 crates / 1266 tests / 52 special forms / 171 natives（[status.md](status.md)，2026-11-27 实测）。
- 外部复盘文档（ChatGPT 产）四处事实错误：ADR-065/068「已裁决」误写「已落地」；engine.rs 已 3,991 行（3,839 为 11-26 旧审计数）；rs/tensor-\* 不存在（张量在 libs/numa 纯 Zio；contribs/native 实为 host/js/proc/py）。
- 两个方案级硬伤及修复方向：①续体 Move/CoW 状态机不自洽（互锁合同第 5 条）；②NaN-boxing 缺规范化不变量 + 指针宽度不通用（第 2/3 条）。
- 方向冲突不采纳：「call-cc 限制在兼容层」顶撞已裁决方向。
- `Value: !Send` 重写评估（ADR-014）：u64 化使 Value 可平凡拷贝（纤程调度收益），但失去编译期线程安全守卫；B1 必须给出守卫替代或明确接受损失。

## 顺序与开工条件

1. **B1 先裁**（ADR-077 值表示）：它是 B2 屏障故事与 B3 捕获故事的锚。
2. **B2 ∥ D1**：ADR-078 GC 与 ADR-080 docstring 互不相干，可并行起草。
3. **B3 收口**（ADR-079 栈×续体）：读 B1/B2 定稿后统一 065/uncloneable 合同，并把 G1 并入。
4. 三份互审通过后注册进 adrs.org；编号以注册时现存最大号+1 为准。✅ 2026-11-29 已注册：ADR-077/078/079/080 落档（注册时现存最大号核对为 076，无冲突顺延）；配套销账同批完成（00 章 G1/G2 收编改写、07 章 R-CTRL-05/06 升级引用、13 章 R-FFI-07 新条款、14 章 Capability 位补行、adrs.org 065 状态行标注「实现合同已冻结（ADR-079）」）。
5. **批次二开工条件**：与表示层无耦合者（072 严格 Lisp-2、061 阶段二三）可先行；069/062/065/067 等对应 ADR 条文定稿后冻结实现合同再开工——065/067 的冻结依据（ADR-079 条文 9/8/11/12）已注册就位，两行开工不再等第二份设计裁决。
6. Wave C/D 其余项在 B 轨注册后逐项立 ADR。✅ B 轨已注册，Wave C/D 立项解锁。

## 证据纪律与风险

每份 ADR 必含五段：现状盘点（文件/行）→ 候选空间 → 裁决与理由 → 迁移影响 → 风险与开放问题。实现证据四列口径沿用 v0.8-program.md。

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| canonical-NaN 遗漏路径（算术溢出、FFI 边界、wire 反序列化） | 带载荷 NaN 被误读为指针解引用 | B1 边界清单 + debug 断言全开 |
| 分段栈工程半径大 | B3 排期压力 | 若选捕获即拷贝，须附 O(深度) 实测证据；方向不因工程量降级 |
| `!Send` 守卫丢失 | 跨线程误用回归面 | B1 给守卫替代方案并记 ADR-014 修正 |
| G1/G2 缺口静默缩水 | 00 章台账失真 | B3 定稿时逐条对照 00 章 |
| 互锁 ADR 分头起草漂移 | 三份互相矛盾 | 一致性互审通过才注册 |

## 进度检查点

- [x] 计划落档（本文件 + v0.8-program.md 指针）
- [x] ADR-077 值表示草案（B1）
- [x] ADR-080 docstring 注释归附制草案（D1）
- [x] ADR-078 GC 草案（B2，读 077 定稿）
- [x] ADR-079 栈×续体草案（B3，读 077/078 定稿，收口 065/uncloneable + G1）
- [x] 注册进 adrs.org（2026-11-29：ADR-077/078/079/080 落档，状态「已采纳（语义裁决）」；配套销账——00 章 G1/G2、07 章 R-CTRL-05/06、13 章 R-FFI-07、14 章 Capability 位、065 状态行——同批完成）
- [x] Wave C/D 其余 ADR 立项（2026-11-29：**ADR-081 AMOP 开放**／**ADR-082 CFFI Tier1**／**ADR-083 module 合同冻结**／**ADR-084 unbound-capability 解耦**／**ADR-085 类型层级与槽协议五态** 全部注册进 adrs.org，状态「已采纳（语义裁决）」，五段全文存 docs/design/drafts/；并发载体收口不另起炉灶，随 ADR-067/032 实现）
- [x] ADR-086 letfn 绑函数命名空间（Wave A 补裁，2026-11-29：ADR-059 决定 7 与 ADR-072 决定 1 在 letfn 上撞车的收口；已注册 + 已实现 + spec 04 章 R-EVAL-15）
- [x] ADR-067 future-call fiber 化落地（2026-11-29：并发面实现 + 13 条新合同 `future_contract.rs` + agent 修掉 4 个真 bug；spec 08 章 R-CONC-02 改写）
- [x] G1/G2 逃逸通路 wind-after 义务矩阵（ADR-079 条文 6，2026-11-30）——原始 episode error 折叠 + dispatch marker 条件句柄/最外层清理；五行合同通过，`dynamic_wind_contract` 18/18、`termination_priority_contract` 6/6
- [x] Criterion 捕获锚两枚 + 深度扫描一次（ADR-079 条文 2，2026-11-30）——`capture_bench` 覆盖 call-cc/pause/baseline × 深度 1/10/100/1000；两次有效测量存于 `benchmarks/history/capture-anchors-2026-11-29.md` 与 `capture-anchors-2026-11-30.md`
- [x] ADR-062 UninitializedBinding 运行期语义（2026-11-30）——AST/meta/VM 三面 + catch 类别合同完成（14 条）；顶层/作用域前向引用分界冻结；警告级静态诊断仍待诊断基础设施
- [x] ADR-081 AMOP 开放点边界（2026-11-30）——目标解析两形态类型化（三面共用 `resolve_method_target`）+ `amop_contract.rs` 六条三面；spec 09 章扩展点权限段
- [x] ADR-068 update-class 事务化（2026-11-30）——类身份/修订模型 + `update-class` 事务（diff／兼容性检查／原子切换）+ 惰性实例迁移 + 在途版本钉；三面 10 条合同通过，`zos_contract.rs` 重定义段改写；顺带修掉 AST/meta 面多形式方法体的既有缺陷

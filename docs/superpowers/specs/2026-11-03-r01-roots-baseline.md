# R01 基线：堆 roots 清单与循环滞留实测

日期：2026-11-03。状态：**基线记录（本轮实测），不是回收方案决定**。本文件给 R01 的 roots/owner 合同提供起点：现在到底有哪些根、循环引用今天泄漏多少、逃逸闭包的行为边界在哪。回收设计（tracing GC、弱引用政策、跨堆 roots）仍按 [ADR-015](../../adrs.md) 属 R01 正式工作包，须采纳后实现。

关联：[架构评审](../../language-ecosystem-review.md) §B9 · [路线图](../../ecosystem-roadmap.md) R01 行 · [IO 评审](2026-11-02-composable-io-review.md) §5（Scope≠GC）。

## 1. Roots 清单（源码可见，2026-11-03 @ 5795dce+本地修改）

| 根来源 | 锚点 | 生存期 |
| --- | --- | --- |
| 全局语言环境（std/内建/模块注册表） | `bootstrap::language_context` 的根 Env | 会话全程 |
| 会话持有的 `EvalContext`（Env 链、SourceMap、module 表） | `langs/core/src/context.rs` | 会话全程 |
| VM 闭包捕获：`Rc<RefCell<BindingCell>>`（!Send） | `langs/core/src/bytecode.rs` `Closure` | 随引用图 |
| AST 闭包捕获：`Arc<Env>`（可成环） | `langs/core/src/eval.rs` / `value.rs` | 随引用图 |
| 编译来源登记（thread-local 缓存，评审 §4.4 已记录的张力点） | `bytecode.rs` 编译来源/绑定登记 | 进程级 |
| FFI：JS 引擎句柄（realm id 校验）与回调表 | `contribs/native/js/src/lib.rs` | 引擎实例 |
| harness 会话：输出缓冲、cancel token、in-flight 记录 | `harness.rs` `Session` | 会话全程 |
| 镜像恢复的显式 roots（按名绑定） | `image/save.rs`、`image/restore.rs` | 恢复后随上下文 |

## 2. 循环滞留实测（本轮运行，dev profile，macOS arm64）

程序（`/tmp/r01/cycle-K.zio`）：

```zio
(loop [i 0]
  (if (< i K)
    (do (def f (fn [] f)) (recur (+ i 1)))
    :done))
```

每轮 `(def f (fn [] f))` 产生 Env→Function→Env 的自引用环（ADR-015 记录的形状）。对照组把闭包换成整数绑定（`def g (+ i 1)`），同样迭代。测量：`/usr/bin/time -l` 的 maximum resident set size（macOS 单位为字节）。

| K | 对照组峰值 RSS | 循环组峰值 RSS | 增量 |
| --- | --- | --- | --- |
| 1 000 | 84.9 MB | 85.8 MB | +0.9 MB |
| 20 000 | 84.9 MB | 101.7 MB | +16.8 MB |
| 80 000 | 84.9 MB | 152.3 MB | +67.4 MB |

**读数**：对照组平坦（迭代本身不留驻留），循环组线性增长，斜率约 **0.84 KB/自引用闭包**（dev 构建，含 Env、Function 与绑定单元；release 数字另测）。这正是"引用计数无法回收环"的实测基线：当前没有任何回收路径，长会话持续执行此类定义将无界增长。

复现命令：

```sh
# 生成程序后
/usr/bin/time -l ./target/debug/zio-cli /tmp/r01/cycle-80000.zio
/usr/bin/time -l ./target/debug/zio-cli /tmp/r01/ctrl-80000.zio
```

## 3. 逃逸闭包与身份（现状，非建议）

- 闭包按 `Arc::ptr_eq`／`Arc::as_ptr` 身份（语料 `examples/corpus/values-equality.zio`：同函数 true、同体异函数 false）——逃逸后身份稳定可调用，全局 Weak 化会破坏这一点（ADR-015 结论，实测合同在 toolchain/runtime 合同内）。
- 循环闭包可保存进镜像（M01 合同覆盖 env↔fn 环），恢复后身份保持——回收设计不得破坏镜像身份。

## 4. R01 后续交付的验收要求（从评审与路线图收拢，不含新决定）

1. 环回收后逃逸闭包仍有效：`f` 逃逸到外部绑定后调用成功、身份不变。
2. 回收不依赖退出/进程结束：重复会话内的 RSS 曲线在回收生效后进入稳态（对比本文 §2 的线性斜率）。
3. FFI callback 与宿主句柄进入 roots 图：释放后句柄失效按名报错（F01 对齐）。
4. 镜像/VM binding cell 的 owner 归属与关闭顺序和 I03/A01 合同一致。
5. 全部测量记录平台、构建 profile、重复次数；本文的 dev-profile 数字是下界参考，不是性能承诺。

## 5. 明确不在本文件决定的事

- 采用 tracing GC、引用计数+周期检测、世代策略中的哪一种；
- Weak Env 的合法使用边界；
- 跨堆/跨线程 roots 的表示。

这些是 R01 正式规格的内容；本文件只固定"现在有什么根、环泄漏实测多少、哪些合同不能被回收破坏"。

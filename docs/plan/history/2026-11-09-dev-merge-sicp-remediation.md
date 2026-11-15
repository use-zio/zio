# dev 合并 sicp-remediation 执行记录 — 2026-11-09

前置:AR-06/07/08 已在 dev 落地(6617dbd / d75327b / 6f16b3d,主锚点 1365→589ns/迭代)。本记录 = [SICP 整改批次](2026-11-09-sicp-remediation-execution.md)的 dev 合并与合并后验证。

## 合并(b228bd1)

- `git merge sicp-remediation` 进 dev:engine.rs / types.rs / continuation_contract.rs **自动合并成功**;唯一冲突 docs/adrs.md(两侧各自尾部追加 ADR)——保留 HEAD 全文(ADR-039/040)并追加 sicp 分支的 ADR-041 完整章节,三章共存。
- **语义验证重于文本合并**:合并后必须重跑 continuation_contract(22 项)——P1 CallCC 修复与 AR-06 新调用协议的兼容性不能靠 git 推断。

## 合并后修复(两处 AR-06/08 迁移漏改)

1. `wasm.rs`(commit「fix(core): --all-features 门控断裂修复」):AR-08 的 `Value::NativeFunction(Arc<NativeFn>)` 装箱与 AR-06 的 `&[Value]` 签名迁移漏了门控模块——7 处 `NativeFn::new` 补 `.into()`、2 处 `Value::Vector` 补 `Arc::new(im::Vector)` 装箱。**门控模块不在默认构建、改签名时必漏——既有坑第三例**(WP-05 Gc 导入、AR-05 前的 wasm Gc 导入同款),建议后续在 CI 加 `--all-features check` 硬门。
2. `continuation_contract.rs` 一处测试构造补 `.into()`(commit「fix(test)」)。

## 统一验收(dev 合并树)

- `RUST_MIN_STACK=134217728 cargo test --workspace --all-features --no-fail-fast`:**CARGO_EXIT:0,59 套件 693 用例零失败**(较整改批次的 58/683 多出的正是 AR-06 的 global_slot_contract 10 用例);continuation_contract 22 passed(10 既有 + 12 形态矩阵)——**P1 CallCC 修复在 AR-06 新调用协议下语义保持**。
- `self-build --verify` exit 0(canonical bytes equal)。
- CLI 五形态探针:105 / 5 / 6 / 5 / 99 全对。

## 范式级性能前后对照(同机连续,冷窗口;old=45e808c 对照二进制,new=dev 合并树 release)

| 负载 | old | new | 降幅 |
| --- | --- | --- | --- |
| fib 30(2.69M 调用,减 noop) | 3.01s ≈ 1108ns/调用 | **0.99s ≈ 368ns/调用** | **−67%** |
| sum 10M 循环 | 9.73s ≈ 972ns/迭代 | **2.82s ≈ 282ns/迭代** | **−71%** |
| S5 流(素数筛至 541 + π 级数) | 0.24s | 0.17s | −29% |
| S6 元循环求值器全套 | 0.70s | 0.58s | −17%(编译主导,符合 WP-04 结论) |
| S7 CPS 穷举(8000 组合回溯) | 0.25s | 0.16s | −36% |

正确性全部保持:S6 3628800/5050/49、S7 [3 4 5] / 12 解 / [1 4 2] 逐项一致。

**解读**:AR-06/07/08 三杠杆(调用协议 + 调用点缓存 + Value 32B 装箱)使 SICP 七大检验的热执行全部落入 <0.2s 冷窗口;与 CPython 的热执行差距从审核时的 ~25× 收窄到 **~7×**(sum)/ ~8×(fib);与 V8 的差距从数百倍收窄到 ~100× 量级。审核报告 §5.5 预估的"调用协议改造 ~50%"已被超越(−67~−71%)。剩余空间:AR-09 取指瘦身、JIT 另立项。

## 后续

- 未推送;dev 上未推送批次累计(含 AR-06/07/08 与本合并)由用户统一指示。
- status.md/feature-matrix 的数字(643→693 tests、132 natives)待下一次 `tools/project-status.sh --check` 重生成。

# 0.3 发布计划与切片台账

> 本文件是 0.3 发布的唯一进度权威。审核证据：/tmp/zio-03-audit/AUDIT.md（2026-11-11 五镜头审核，全部判定 CLI 实跑）。
> 分支 release/0.3（自 dev f9d3f51，PR #19 合并后）。部署：推送后用户 Dokploy Redeploy。

## 目标（用户口径）

1. **语法完备**：多 arity、解构、字符串库补齐；已知缺陷收口；CL 形状兼容层（defun 等）；call/cc 保持完整支持。
2. **特性覆盖**：stdlib 缺口按审核矩阵补齐；探索原语（help/doc/apropos/describe）全对象覆盖。
3. **开发可用**：native 元数据 132 全覆盖、特殊形式文档、结构化注释提取强化（def/模块级）、错误消息修正。
4. **文档全量重写（org-mode）**：落地页语料整理脉络，含此前模块；函数地图（可搜索/看示例/执行测试）；语法规范全集覆盖。
5. **落地页**：zio 代码块可编辑/可执行/共享实例/块下输出；底部常驻 REPL。
6. 发布：版本 0.3.0、CHANGELOG、npm 包、tag、PR。

## 语言切片（串行子代理，共享 worktree /Volumes/Data/Projects/zio-03-wt/release-0.3）

| 切片 | 内容 | 文件 | 验收 | 状态 |
|---|---|---|---|---|
| L1 | 多 arity fn/defn + 解构 | patterns.rs 新建 + bindings/letloop + compiler.zio + evaluator.zio（两处偏差已申报） | 五门全绿：666/0、self-build 字节相等、锚点 +1.06%、A.3 转绿（2bdf4f3） | done |
| L2 | 字符串 natives：str-upper/str-lower/str-capitalize/str-replace/str-index-of/subs/str-reverse（char 感知） | builtins/strings.rs | 每函数 3+ 用例；带 metadata | pending |
| L3 | stdlib 整改：partial 修复（concat 前移）+ 序列一致性（first/rest/last/count nil 安全、nth 越界消息、take/drop/filter 向量入向量出、map 多集合）+ when-let/if-let 等宏 | libs/std/core.zio | B.4 用例全过；既有 stdlib 测试绿 | pending |
| L4 | CL 兼容层 libs/std/cl.zio：defun/defvar/defparameter/labels/flet/dolist/prog1/ignore-errors/when-let/if-let（宏实现，文档标注语义差异点） | libs/std/cl.zio + require 注册 | 形状用例实跑；`;; doc:` 全覆盖带示例 | pending |
| L5 | 语义修复：set! 未绑定类型化拒绝；catch 三元形状 `(catch type e body…)`；宏展开错误 span 回落调用处 | special/data.rs、zos_forms.rs、macros.rs/eval.rs | D.1 复现脚本 span 合法；S10 用例 | pending |
| L6 | 续体跨 form 类型化拒绝（"continuation escaped its run"） | langs/cli/src/main.rs + vm | D.2 脚本改显式错误；单帧 call-cc 不回归 | pending |
| L7 | native 元数据 132 全覆盖 + 特殊形式文档表（37 签名+doc）+ (doc)/(exports) 原语 + apropos 覆盖模块符号 + def/模块级文档提取 | builtins/*.rs、special/mod.rs、query.rs、query_metadata.rs | `(apropos "" 0 100)` documentation 全 :available；四类对象 help 全通 | pending |
| L8 | 性能基线更新：bench.sh 基线记录刷新（sum_10M 1337ms/fib_30 ~670ms）+ criterion 锚点台账更新 | plan/benchmarks.md | 无回归记录 | pending |

**不做（0.3 明确排除）**：`~`→`,` unquote 改记号、ratio/点对、setf、optional/:key 参数、tagbody/go、`#tag`、docstring 形状（ADR-025 单一来源保持）、amb 跨帧异常修复（保持 book 已知声明 + CPS 前置）、`017` 八进制语义（文档化）。

## 文档与站点切片（主会话 + 子代理并行）

| 切片 | 内容 | 状态 |
|---|---|---|
| D1 | org 渲染管线：uniorg 解析 .org → HTML；`#+BEGIN_SRC zio` 块输出 `<pre data-zio-block>` 标记 | pending |
| D2 | 落地页语料重写（org，apps/site/content/）：intro/tutorial/syntax（语法全集）/language-reference（形状决策 G13 全项）/sicp-guide/examples（覆盖全部语法+基础函数） | pending |
| D3 | 函数地图：符号元数据→JSON 导出工具（describe-symbol/apropos 程序化）→ 可搜索页面 + 每函数示例运行 + 示例即测试 | pending |
| D4 | 代码块交互升级：可编辑/执行/共享单实例/块下输出/底部常驻 REPL（复用 engine.ts + doc-worker 基础） | pending |
| D5 | 示例补齐：core.zio 73 函数核心 sequence/string API 配示例块（libdoc-convention 缩进格式） | pending |

## 发布切片

| 切片 | 内容 | 状态 |
|---|---|---|
| R1 | 版本 0.3.0（Cargo.toml / npm package.json）+ CHANGELOG | pending |
| R2 | 全量验收门：`RUST_MIN_STACK=134217728 cargo test --workspace --all-features` 0 failed + self-build 字节相等 + bench 无回归 + 站点构建 + 浏览器打开验收 | pending |
| R3 | 推送 release/0.3 → PR → 用户确认合并 → 外层 zios 指针推进 → 用户 Dokploy Redeploy | pending |

## 纪律（历轮沉淀，违者返工）

- 子代理只允许改台账列出的文件；完成后主会话 `git diff --stat` 逐 hunk 核对；禁止代理跑 `cargo fmt`（rustfmt 污染事故先例）。
- cargo 退出码重定向文件验证（管道掩盖退出码连环坑）；全量门 = `cargo test --workspace --all-features`（门控模块断裂唯一防线）。
- Criterion 疑似回归一律复测（AST 轴噪声带 ±4~6%）；bench 窗口热漂移冷却 ≥90s 复测。
- 站点改动构建后在真实浏览器检查导航与渲染；语法示例逐块 fresh CLI 验 stdout/错误。
- 文档职责表遵守 AGENTS.md；实跑证据进 plan/，不冒充验证。

## 执行日志

- 2026-11-11：审核完成（AUDIT.md）；release/0.3 worktree 建立（f9d3f51）；本计划落盘。watchdog automation-a924f97b 每 15 分钟巡检（/tmp/zio-03/STATE.md 双判活协议）。
- 2026-11-11 凌晨：D1/D4 站点交互层落地并浏览器全验（4157370）——org 渲染管线（uniorg loader）、逐块编辑/执行/共享 Worker 会话/底部常驻 REPL；三个关键 bug 修复（doc-worker 改持久 eval、spawn readyPromise 误置空致每运行新开会话、wasm 陈旧包需 cache-buster+重建）；D3 函数地图落地（7d1f0b9，282 符号搜索/过滤/签名/文档实测）；D2 五篇语料落地（intro/tutorial/syntax/contribute/libraries，全部示例 CLI 实跑 EXIT:0，实跑纠正 cond 列表子句/with-handlers decline 语义/defpackage 形状等五处）；旧 mdx 语料退场（91f6b5f）。L1 完成（2bdf4f3，五门全绿，主会话独立复核 A.3 全过）。L2 派发。

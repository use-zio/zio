# SICP 二轮重构进度台账（watchdog 状态文件）

- 分支：`refactor/sicp-r2`（zio 子模块，基线 dev@7d109a0）
- 切片合同：`plan/audit-remediation.md` "二轮 SICP 审核（2026-11-10）：R/D/P 系列" 章节（每片的验收门禁、不做事项以该章节为准）
- 审核报告：`plan/history/2026-11-10-sicp-triple-audit.md`
- **心跳（heartbeat）**：`2026-11-10T11:15:00+08:00`（主会话每完成一步更新此处；watchdog 以本文件 mtime 与心跳判断会话是否存活）

## 文档片实跑新发现（2026-11-10，R8c/D-4 探针）

1. **编译面宏遮蔽特殊形式**（推翻三轮审核 I-8 的断言"37 名 defmacro 均被拦截"）：CLI 实跑 `(defmacro and [x] 999)` 后 `(and 1 2)` 按宏展开报其 arity 错误，且遮蔽作用于后编译的函数体。AST/元循环面仍是特殊形式优先（eval.rs:374 实现事实）。两面规则已如实写入 book/syntax-reference.md §3.1（两面表格），属文档化现状而非裁决改动；是否统一两面（宏是否应遮蔽保留名）待 ADR。
2. **span 缺陷（待修）**：遮蔽宏的 arity 错误 span 指向源外位置（3 行文件报 line 855, col 37）——违反"span 四项可观察"合同口径，建议列入下轮缺陷清单。

## 切片清单（状态：pending / in-progress / done）

| # | 切片 | 状态 | 提交 | 验证 |
|---|------|------|------|------|
| 1 | R1 收尾 AR-09（Outcome 协议 + AR-07/08/09 台账） | done | 4d831fb | 编译绿 + 6 关键合同绿 + Criterion 主锚点 −6.7% + 全量套件 + self-build exit 0 |
| 2 | R2 cleanup 去重 | done | 本批 commit | vm_condition 20 + condition_restart 12 + dynamic_wind 10 绿 + 批次全量套件绿 |
| 3 | R4 死代码清理 | done | 本批 commit | 单元测试 185 绿 + self-build exit 0 + 批次全量套件绿 |
| 4 | D-2 compiler loop 单表达式检查 + 合同 | done | 本批 commit | toolchain_contract 30 绿（新增 loop_body 合同）+ self-build exit 0 |
| 5 | D-6 pipeline.zio 报错时点注释 | done | 本批 commit | 文档性改动，与 D-2 同批 self-build |
| 6 | R3 测试迷你 reader 收敛 | pending | — | — |
| 7 | R5 engine 观测/符号臂提取 | pending | — | — |
| 8 | R7 打印/Display 去重 | pending | — | — |
| 9 | P-1 观测门内移 + verify 引用化 | in-progress | 未提交 | 定向合同绿（global_slot 10 + vm_condition 7 + heap_lifecycle 10）；Criterion p0→p1：recursion_unit **−7.5%**、主锚点 −1.6%，AST 轴 ±4% 噪声复测证伪（3/4 回落基线）；全量门跑中 |
| 10 | P-2 code/constants slice 化 | done | a0c361c | image/toolchain/vm_loader 合同绿 + self-build exit 0；Criterion p1→p2 冷却复测：macro_unit −9.6%、recursion −3.0%、主锚点 −1.6%（首窗回归经冷却重测证伪为热漂移）；全量门 exit 0 |
| 11 | P-3 实参直迁 bind_locals | in-progress | 未提交 | 实施期续体合同抓住 callee 未出栈的栈错位（form_matrix 3 红→修复→22 绿）；pause/toolchain/vm_condition/heap/meta_interpreter 全绿 + 单元 185 绿；p3 对照窗跑中 |
| 11 | P-3 实参直迁 bind_locals | pending | — | — |
| 12 | R6 run_loop 指令族拆分（独立批次，配冷窗） | done | 本批 commit | RunState + 5 族 exec 函数（43/43 臂机械审计逐字等价）；全量 560 绿；Criterion r6 vs p3：VM 轴 sum_loop −23.9%/recursion −13.9%（两窗一致）、compile −2.7~−5.1%、AST ±2.6% 噪声带内；bench.sh 冷窗 exit 0（AR-06 以来首窗） |
| 13 | R8 文档/合同补强（含 S-1 修复） | in-progress | 未提交 | R8c 文档已入 a618634；R8b：S-1 红→绿（两面 InvalidForm 同文案同 span，meta 18/18 + self-build exit 0）、wire 46 变体往返 + op 名双层防护（发现纯往返对漏 rename 不设防，已实证）；全量门跑中 |
| 14 | D-5 相等与身份小节 | pending | — | — |
| 15 | D-4 局部 defmacro 边界文档 | pending | — | — |
| 16 | D-1 sicp-guide 修后重跑与改写（含 O-4） | done（O-4 记录异常待查） | 36190d1 | call-cc 全位置 3 形态 + ADR-041 原语 5 名实跑；新增两条实证边界（跨 form 续体失效、call-cc amb 恢复点异常）写入 §2.4 |
| 17 | P-4 fuel 块计费（合同先行） | done | 本批 commit | 合同修订注记先行（6 项，含暂停捕获点保持每指令）；FUEL_BLOCK=16 块计费 + pause_due() 每指令轮询；红→绿实证（meter 101 红/112 绿）；全量 563 绿 + self-build exit 0；Criterion 同窗：主锚点 −3.08%、recursion −3.69%（如实记录低于 PF-2 预估：本机 relaxed RMW 实测 ~1-2ns，原估 3-8ns 偏高） |
| 18 | 测量补课（bench.sh 冷窗 + 逐项台账） | done | 随 R6 批次 | bench.sh 冷窗 exit 0（sum_10M 2469ms/fib_30 843ms）+ 26 项逐项台账入 audit-remediation.md，主锚点链 1365→…→437ns |
| 19 | 推送分支 + gh PR（base: dev） | done | https://github.com/use-zio/zio/pull/19 | 17 commit 全部推送，PR 正文列 R/D/P 各片与测量数字 |

## 中断恢复协议（watchdog 用）

1. 心跳新鲜（<10 分钟）→ 主会话存活，本 watcher 退出，不做任何事。
2. 心跳过期但**验证进程在跑**（`pgrep -f "cargo test|cargo bench|self-build"` 有命中，或 target 下有活跃 zio 测试二进制）→ 主会话在等验证结果，本 watcher 退出，不做任何事。
3. 心跳过期且无验证进程且工作树干净 → 顺序做下一片：先读 `plan/audit-remediation.md` 对应条目（目标文件/验收命令/不做事项），实现 → 跑该片刻片验收门 → 提交（中文 conventional）→ 更新本表 + 心跳。
4. 心跳过期且无验证进程且工作树脏 → `cargo check -p zio-core` 判断：能编译则跑当前片刻片合同，绿则补提交；不能编译或无法判断归属 → `git stash`（标注 sicp-r2-orphan）后重做当前片。
5. **批次门**：全量 `RUST_MIN_STACK=33554432 cargo test -p zio-core` 按**批次**跑（当前批次 = 状态表里未过门的一组文件互斥切片），批次内每片先过自己的定向合同；触及 assets/或编译器的批次加 `self-build --verify`；批次全绿后按片分 commit。P 系列测量片仍单独对照窗。
4. 全部切片 done → `git push -u origin refactor/sicp-r2` → `gh pr create --base dev`（中文标题，正文列 R/D/P 各片与测量数字）→ 本表标记全部 done → CronPauseSelf。
5. 禁止事项：不动父仓库 zios 的 apps/、libs/；不改三份审核原稿结论；P 系列测量片执行前确认无其他测量在跑；不推送非本分支。

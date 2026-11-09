# SICP 二轮重构进度台账（watchdog 状态文件）

- 分支：`refactor/sicp-r2`（zio 子模块，基线 dev@7d109a0）
- 切片合同：`plan/audit-remediation.md` "二轮 SICP 审核（2026-11-10）：R/D/P 系列" 章节（每片的验收门禁、不做事项以该章节为准）
- 审核报告：`plan/history/2026-11-10-sicp-triple-audit.md`
- **心跳（heartbeat）**：`2026-11-10T01:45:00+08:00`（主会话每完成一步更新此处；watchdog 以本文件 mtime 与心跳判断会话是否存活）

## 切片清单（状态：pending / in-progress / done）

| # | 切片 | 状态 | 提交 | 验证 |
|---|------|------|------|------|
| 1 | R1 收尾 AR-09（Outcome 协议 + AR-07/08/09 台账） | in-progress | 未提交 | 编译绿 + 6 关键合同绿 + Criterion −6.7%（全量套件跑中） |
| 2 | R2 cleanup 去重 | pending | — | — |
| 3 | R4 死代码清理 | pending | — | — |
| 4 | D-2 compiler loop 单表达式检查 + 合同 | pending | — | — |
| 5 | D-6 pipeline.zio 报错时点注释 | pending | — | — |
| 6 | R3 测试迷你 reader 收敛 | pending | — | — |
| 7 | R5 engine 观测/符号臂提取 | pending | — | — |
| 8 | R7 打印/Display 去重 | pending | — | — |
| 9 | P-1 观测门内移 + verify 引用化 | pending | — | — |
| 10 | P-2 code/constants slice 化 | pending | — | — |
| 11 | P-3 实参直迁 bind_locals | pending | — | — |
| 12 | R6 run_loop 指令族拆分（独立批次，配冷窗） | pending | — | — |
| 13 | R8 文档/合同补强（含 S-1 修复） | pending | — | — |
| 14 | D-5 相等与身份小节 | pending | — | — |
| 15 | D-4 局部 defmacro 边界文档 | pending | — | — |
| 16 | D-1 sicp-guide 修后重跑与改写（含 O-4） | pending | — | — |
| 17 | P-4 fuel 块计费（合同先行） | pending | — | — |
| 18 | 测量补课（bench.sh 冷窗 + 逐项台账） | pending | — | — |
| 19 | 推送分支 + gh PR（base: dev） | pending | — | — |

## 中断恢复协议（watchdog 用）

1. 心跳新鲜（<10 分钟）→ 主会话存活，本 watcher 退出，不做任何事。
2. 心跳过期且工作树干净 → 顺序做下一片：先读 `plan/audit-remediation.md` 对应条目（目标文件/验收命令/不做事项），实现 → 跑该片刻片验收门 → 提交（中文 conventional）→ 更新本表 + 心跳。
3. 心跳过期且工作树脏 → `cargo check -p zio-core` 判断：能编译则跑当前片刻片合同，绿则补提交；不能编译或无法判断归属 → `git stash`（标注 sicp-r2-orphan）后重做当前片。
4. 全部切片 done → `git push -u origin refactor/sicp-r2` → `gh pr create --base dev`（中文标题，正文列 R/D/P 各片与测量数字）→ 本表标记全部 done → CronPauseSelf。
5. 禁止事项：不动父仓库 zios 的 apps/、libs/；不改三份审核原稿结论；P 系列测量片执行前确认无其他测量在跑；不推送非本分支。

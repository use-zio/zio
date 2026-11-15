# SICP 审核整改批次执行记录 — 2026-11-09

输入:[2026-11-09 SICP 完备性审核](2026-11-09-sicp-completeness-audit.md) §3.1(P1 缺陷)与 §6.3(stdlib/book 建议)。基线 dev @ 45e808c。执行方式:三个子代理并行,各自独立 worktree 分支(文件互斥),合并进 `sicp-remediation` 分支后统一验收。**主工作区的 AR-06 未提交中间态全程未触碰**;工作区内 `target/release/zio-cli`(早于 AR-03)勿用于验证新特性。

## 提交清单(sicp-remediation 分支,未推送)

| commit | 内容 |
| --- | --- |
| `db9c459` | **P1 修复**:call-cc 非尾位置恢复栈序——根因:捕获时把栈上 pending callee(`[:call 1]` 尚未消耗的 f 闭包)一并收进 Continuation 快照,非尾位置恢复时残留槽位被外层 `[:call n]` 当 callee 读取(报 `not a function: integer N`,穿 try/catch)。修复:engine.rs `CallCC` 捕获前弹出 pending callee,以不含 callee 的栈建快照,再把 callee 压回 live 栈供 `[:call 1]` 消耗;快照 + 交付值 = 精确「调用已返回」栈形,对所有位置统一正确。compiler.zio 注释钉死捕获契约(纯注释,括号未动)。continuation_contract 追加形态矩阵 9 项红→绿(3 项旧代码下碰巧对,留作锚点):顶层直接/尾位置/加法实参位/深栈实参位/自定函数调用位/println 实参位/let initializer/嵌套(外层 k、仅内层 k、嵌套挂起逃逸、嵌套函数触发)/实参位 multi-shot。CLI 五形态探针 105/5/6/5/99 全对 |
| `b6f76e7` | **AR-10 stdlib SICP 切片(ADR-041)**:细则先行定稿后合同红→绿。`range-list`(1/2 参,list 版区间);`make-cell`/`cell-get`/`cell-set!`(.zio 闭包包装,零 native、零 Value 表示改动——新变体是 ADR-038/040 性能路线的预留决定;身份沿函数身份 eqv?,Package 先例;受控单线程值盒,非并发原语,ADR-012 边界);`delay`/`cons-stream` 宏 + `force`/`stream-car`/`stream-cdr`(流 = 二元正规表 `[head memo-thunk]`,与审核实证的 s5 绕道逐字同源)。合同 9 用例(43 全绿)含编译路径端到端、memoize 恰一次、尾惰性毒丸、素数筛第 100 项 541、严格拒绝。**顺带修复既有 `let_lint` 违规**:45e808c 上 core.zio 既有 8 处 `let` 引用前序兄弟绑定(基线即红,与 P1 代理的 stash 对照交叉证实),运行时 `let` 本为顺序求值,改 `let*` 行为保持 |
| `3caf725` | **book/SICP 对照章**:`book/sicp-guide.md`(799 行)——为什么用 SICP 检验语言、表示对照五组(pair→正规表/可变结构→闭包 cell/惰性→宏 memo-proc/amb→CPS + call-cc 尾位置边界如实标注/操作表→嵌套 hash-map)、七大检验程序节选、S6 元循环求值器重点、1–5 章对照总表、学习路径。17 个 zio 例子全部 CLI 实跑,并用抽取脚本从章 markdown 重放、与预期 stdout 逐字节比对 0 失败 |

## 统一验收(合并树 c401df9 之后)

- `RUST_MIN_STACK=134217728 cargo test --workspace --all-features --no-fail-fast`:**CARGO_EXIT:0(真实退出码),58 套件 683 用例零失败**(含 let_lint 转绿)。
- `cargo build --release -p zio-cli` + `zio-cli self-build --verify`:exit 0,三阶段 canonical bytes equal(fresh compiled frontend + exact file bytes)。
- 教训复演:第一轮验收用了 `cargo test | grep | tail -60` 管道,exit 0 是 tail 的、统计被截断——与 WP-06 会话记录的"管道掩盖 cargo 退出码"同款,重跑完整落盘版取得真实证据。

## 方法论沉淀

- 子代理并行 + 独立 worktree 分支(文件互斥)+ 主分支顺序合并:三个任务(vm/compiler、stdlib、book)零冲突;独立 worktree 规避共享 target 锁与半途改动互相污染测试编译。
- 两个代理独立发现同一基线既有缺陷(let_lint)即交叉证实,无需额外仲裁。
- 并发限流(3 代理超额度)时按"完成一个槽位再补派"处理,书章代理对代码分支无依赖,后派无损。

## 未做/后续

- 未推送(与既有未推送批次一起等用户指示);合并进 dev 的时机建议等主工作区 AR-06 落定后一起(本分支与 AR-06 在 builtins 签名迁移上无交集,merge 应干净)。
- AR-06/07/08(调用协议/调用点缓存/Value 瘦身)与 AR-09 在主工作区/路线图,与本批次正交。
- AR-06 合入后用同批 S1–S7 程序做范式级性能前后对照(审核报告 §6.4)。

---
id: TASK-31
title: 推进 ADR-027 原语、ZBW2 自举与 FFI
status: In Progress
assignee: []
created_date: '2026-12-26T16:50:04Z'
updated_date: '2026-12-27T11:23:26Z'
labels:
  - architecture
  - self-hosting
  - ffi
  - zbw2
dependencies: []
references:
  - https://github.com/use-zio/zio/issues/109
  - https://github.com/use-zio/zio/issues/110
  - https://github.com/use-zio/zio/pull/114
  - docs/design/adrs.org
  - docs/design/primitive-taxonomy-and-naming.org
  - docs/design/binary-wire-v2.org
  - docs/design/ffi.org
  - docs/book/index.org
  - docs/plan/current.md
  - docs/plan/task-31-adr-027-evidence.md
priority: high
type: task
ordinal: 310
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## 唯一工作分支

使用 GitHub MCP 在 `use-zio/zio` 的 `feat/zbw2-crate-and-p0-fixes` 分支完成本任务全部剩余工作。它包含 PR #114 的基础实现 `98815ea`、设计 `8a0da97c5f` 和待修订实现 `059892b`。先取得最新分支头，按同一 SHA 阅读相关文件。每次提交前核对并保留并发修改，后续从新分支头继续。直接在该分支分批提交，沿用 PR #114 查看 CI。不要新建平行分支、强推、合并主线、发布或删除旧分支。用中文报告。

## 评审后的执行清单

以下任务覆盖静态评审发现、PR 门禁和原始七项验收条件。先核对当前实现并用失败用例锁定问题，再修复真实调用链。已修复的项复用可核验证据，避免重复改写。按依赖从 31.1、31.2、31.4、31.5 开始，31.3 与 31.6–31.8 在相应依赖满足后继续，最后执行 31.9。单项受阻时记录条件，继续其余可执行工作。

- [TASK-31.1 · 修复 PR 114 门禁与 ZBW2 可信装载](./task-31.1%20-%20%E4%BF%AE%E5%A4%8D-PR-114-%E9%97%A8%E7%A6%81%E4%B8%8E-ZBW2-%E5%8F%AF%E4%BF%A1%E8%A3%85%E8%BD%BD.md)
- [TASK-31.2 · 修复构建区预分配、别名逃逸与镜像可变性](./task-31.2%20-%20%E4%BF%AE%E5%A4%8D%E6%9E%84%E5%BB%BA%E5%8C%BA%E9%A2%84%E5%88%86%E9%85%8D%E3%80%81%E5%88%AB%E5%90%8D%E9%80%83%E9%80%B8%E4%B8%8E%E9%95%9C%E5%83%8F%E5%8F%AF%E5%8F%98%E6%80%A7.md)
- [TASK-31.3 · 打通真实模块的 ZBW2 互读、裁剪与编译固定点](./task-31.3%20-%20%E6%89%93%E9%80%9A%E7%9C%9F%E5%AE%9E%E6%A8%A1%E5%9D%97%E7%9A%84-ZBW2-%E4%BA%92%E8%AF%BB%E3%80%81%E8%A3%81%E5%89%AA%E4%B8%8E%E7%BC%96%E8%AF%91%E5%9B%BA%E5%AE%9A%E7%82%B9.md)
- [TASK-31.4 · 修复流回退递归与写端终态](./task-31.4%20-%20%E4%BF%AE%E5%A4%8D%E6%B5%81%E5%9B%9E%E9%80%80%E9%80%92%E5%BD%92%E4%B8%8E%E5%86%99%E7%AB%AF%E7%BB%88%E6%80%81.md)
- [TASK-31.5 · 接入真实任务调度、独立 VM 和有界邮箱](./task-31.5%20-%20%E6%8E%A5%E5%85%A5%E7%9C%9F%E5%AE%9E%E4%BB%BB%E5%8A%A1%E8%B0%83%E5%BA%A6%E3%80%81%E7%8B%AC%E7%AB%8B-VM-%E5%92%8C%E6%9C%89%E7%95%8C%E9%82%AE%E7%AE%B1.md)
- [TASK-31.6 · 让外语声明和调用受真实宿主授权约束](./task-31.6%20-%20%E8%AE%A9%E5%A4%96%E8%AF%AD%E5%A3%B0%E6%98%8E%E5%92%8C%E8%B0%83%E7%94%A8%E5%8F%97%E7%9C%9F%E5%AE%9E%E5%AE%BF%E4%B8%BB%E6%8E%88%E6%9D%83%E7%BA%A6%E6%9D%9F.md)
- [TASK-31.7 · 实现共享映射、只读访问和租约收割](./task-31.7%20-%20%E5%AE%9E%E7%8E%B0%E5%85%B1%E4%BA%AB%E6%98%A0%E5%B0%84%E3%80%81%E5%8F%AA%E8%AF%BB%E8%AE%BF%E9%97%AE%E5%92%8C%E7%A7%9F%E7%BA%A6%E6%94%B6%E5%89%B2.md)
- [TASK-31.8 · 打通锁定 Python 环境和生产 ZBW2 会话](./task-31.8%20-%20%E6%89%93%E9%80%9A%E9%94%81%E5%AE%9A-Python-%E7%8E%AF%E5%A2%83%E5%92%8C%E7%94%9F%E4%BA%A7-ZBW2-%E4%BC%9A%E8%AF%9D.md)
- [TASK-31.9 · 完成 TASK-31 全部验收并更新实证](./task-31.9%20-%20%E5%AE%8C%E6%88%90-TASK-31-%E5%85%A8%E9%83%A8%E9%AA%8C%E6%94%B6%E5%B9%B6%E6%9B%B4%E6%96%B0%E5%AE%9E%E8%AF%81.md)

## 设计与执行约束

先读 `AGENTS.md`，再读 `docs/design/adrs.org` 的 ADR-020、027、028。ADR-020 已采纳四类执行边界，ADR-027 和 028 仍是提议。对照 `docs/design/spec/`、`docs/book/index.org` 的可执行示例入口和 `docs/plan/current.md`。参考 #109、#110、PR #114 和 TASK-23、24、30，避免重复实现。遇到冲突，用具体程序和源码说明取舍，保留 Edition 1 合同。

## 工作顺序

1. **词汇与边界**。对读 `langs/core/src/builtins/`、`langs/core/assets/std/`、`libs/std/src/` 和 `docs/design/primitive-taxonomy-and-naming.org`。核对已有名字、调用者、返回值、失败方式和所有权。按需纠正 ADR 与 Book。基础操作先取无前缀主名，`/` 用于模块限定。区分 Prelude、库宏、泛型、效应请求和 VM 机制。保持严格 Lisp-2、`#'`、`call`、词法遮蔽和完整方法组合。不要按拼写识别内建或保留旧提案别名。
2. **第一批可验收改动**。从 Book 第 1 章 `byte-operations` 和第 7 章 `wire-frame` 反推最小字节操作。先实现 `size`、只读共享 `view`、`count`/`get` 与独立 `copy` 的一条完整路径，补正反例，再推进 `with-buffer`、`capacity`、追加、批量复制、填充、字段回填和发布。范围按字节，索引按元素。`(view b :start 2 :end 6 :as :u16)` 应覆盖四字节、两个元素。正常退出交付不可变的已写前缀，异常退出不发布，旧别名不能再写。
3. **ZBW2 自举**。对照 `langs/zbw/` 和 `langs/core/src/vm/wire_zbw2/`。推进 `decode`、`encode!`、定宽数、ULEB128、ZigZag 和 CRC32C。用纯 Zio 实现写侧、裁剪和 Frame 编排，Rust 保留 Stage-0 只读加载、可信校验及必要内存机制。独立黄金向量、跨实现互读和编译固定点通过后再淘汰重复路径。
4. **效应与互操作**。依次验证 `read-chunk`、`read-into!`、`write-chunk`、`write-all`、`finish`、`close`，以及 `with-tasks` 指定隔离、`spawn`、`await`、`cancel` 和邮箱。真实 I/O、时钟、随机种子、任务及外语请求受处理器、宿主授权与 Extent 管理。沿用 `now-ms` 和 `monotonic-ms`。按 ADR-020 用普通函数槽承接 `:host`、`:native`、`:component`、`:process`，由提供者处理 `ForeignOpen` 和 `ForeignCall`。先打通已锁定 Python 进程的一次真实调用，再覆盖句柄、共享窗口和批量数据。核对清单、回调屏障、撤权和平台裁剪。禁止跨进程传裸指针或静默降低隔离等级。

## 交付与验证

每次完成一项可独立验收的改动，附修改路径、依据、测试结果和下一个未通过的条件。保留单一字节码 VM 与无 JIT 基线。Desktop、WASM/WASI 和 ESP32 的结果分开记录，设备端关注 320 KB RAM 约束、Flash XIP、峰值内存、每块复制量与跨界次数。性能结论需要测量。

运行受影响的合同、`just test-org-syntax org_corpus --nocapture` 和 `just status-check`。实现可用后把相应 `skip planned` 转成 `stdout` 或 `stderr`，逐例验证。决策放 ADR，稳定语义放 spec，用法放 Book，实证放 `docs/plan/`。

使用 GitHub MCP 的文件与提交能力交付代码、测试和文档，不能止于分析或第一批补丁。可用本地环境时通过 Backlog.md CLI 管理任务。仅有 GitHub MCP 时按现有任务文件格式维护状态、依赖和验收项，利用同一提交的 Actions 记录验证。无法执行的设备或环境检查列出缺口和命令，保持对应项未勾选。每次修复写明提交 SHA、测试结果及证据链接，最终对照 `docs/plan/task-31-adr-027-evidence.md` 核对全部七项 AC。若能使用子 agent，只用 `magpie/group/cheap`，否则独立完成。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 按词根核对已有接口和提议，给出复用、删除或新增的源码依据，文档与调用示例一致，局部同名函数和已捕获函数值保持各自绑定。
- [x] #2 共享视图的字节数、元素数、端序、空窗口、越界和非整宽有实跑用例，合法源写入对视图可见，独立副本不变，根租约失效后拒绝访问。
- [x] #3 构建区覆盖重叠复制、回填不增长、容量耗尽、冻结后别名、异常退出和失败不部分写入，Book 对应例已转成可执行合同。
- [x] #4 ZBW2 独立向量核对编码、读取、裁剪和自举固定点，覆盖非最短整数、截断、错误校验、坏目录、预算超限及容器拒绝活动资源。
- [x] #5 短写不重复提交，写端确认与关闭分开，取消竞争只交付一次，隔离任务拒绝父闭包和活动句柄，邮箱区分 nil 消息与关闭。
- [x] #6 外语清单预检和调用时撤权均有拒绝用例，进程调用覆盖拆帧、粘包、崩溃、迟到释放与代际复用，物理访问结束前不得复用内存。
- [ ] #7 各阶段在 docs/plan 中给出可复现的合同、Book、目标平台和性能证据，明确未验证项，保留失败记录，未满足条件不得标为完成。
<!-- AC:END -->

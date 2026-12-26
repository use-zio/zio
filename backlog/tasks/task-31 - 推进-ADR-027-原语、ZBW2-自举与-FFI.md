---
id: TASK-31
title: 推进 ADR-027 原语、ZBW2 自举与 FFI
status: To Do
assignee: []
created_date: '2026-12-26T16:50:04Z'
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
priority: high
type: task
ordinal: 310
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## 从这里开始

在 `use-zio/zio` 推进可由 Zio 自身编写的二进制工具链和跨语言调用。用中文工作。GitHub MCP 读取本任务所在分支 `docs/adr-027-backlog`，先取得分支头 SHA，后续按该 SHA 读取文件，避免混入默认分支的旧提案。设计基线为 `8a0da97c5f`。续作时先核对已有提交、PR 与验证记录，从首个缺证据的验收项继续。

先读 `AGENTS.md`，再读 `docs/design/adrs.org` 的 ADR-020、027、028。ADR-020 已采纳四类执行边界，ADR-027 和 028 仍是提议。对照 `docs/design/spec/`、`docs/book/index.org` 的可执行示例入口和 `docs/plan/current.md`。参考 #109、#110、PR #114 和 TASK-23、24、30，避免重复实现。遇到冲突，用具体程序和源码说明取舍，保留 Edition 1 合同。

## 工作顺序

1. **词汇与边界**。对读 `langs/core/src/builtins/`、`langs/core/assets/std/`、`libs/std/src/` 和 `docs/design/primitive-taxonomy-and-naming.org`。核对已有名字、调用者、返回值、失败方式和所有权。按需纠正 ADR 与 Book。基础操作先取无前缀主名，`/` 用于模块限定。区分 Prelude、库宏、泛型、效应请求和 VM 机制。保持严格 Lisp-2、`#'`、`call`、词法遮蔽和完整方法组合。不要按拼写识别内建或保留旧提案别名。
2. **第一批可验收改动**。从 Book 第 1 章 `byte-operations` 和第 7 章 `wire-frame` 反推最小字节操作。先实现 `size`、只读共享 `view`、`count`/`get` 与独立 `copy` 的一条完整路径，补正反例，再推进 `with-buffer`、`capacity`、追加、批量复制、填充、字段回填和发布。范围按字节，索引按元素。`(view b :start 2 :end 6 :as :u16)` 应覆盖四字节、两个元素。正常退出交付不可变的已写前缀，异常退出不发布，旧别名不能再写。
3. **ZBW2 自举**。对照 `langs/zbw/` 和 `langs/core/src/vm/wire_zbw2/`。推进 `decode`、`encode!`、定宽数、ULEB128、ZigZag 和 CRC32C。用纯 Zio 实现写侧、裁剪和 Frame 编排，Rust 保留 Stage-0 只读加载、可信校验及必要内存机制。独立黄金向量、跨实现互读和编译固定点通过后再淘汰重复路径。
4. **效应与互操作**。依次验证 `read-chunk`、`read-into!`、`write-chunk`、`write-all`、`finish`、`close`，以及 `with-tasks` 指定隔离、`spawn`、`await`、`cancel` 和邮箱。真实 I/O、时钟、随机种子、任务及外语请求受处理器、宿主授权与 Extent 管理。沿用 `now-ms` 和 `monotonic-ms`。按 ADR-020 用普通函数槽承接 `:host`、`:native`、`:component`、`:process`，由提供者处理 `ForeignOpen` 和 `ForeignCall`。先打通已锁定 Python 进程的一次真实调用，再覆盖句柄、共享窗口和批量数据。核对清单、回调屏障、撤权和平台裁剪。禁止跨进程传裸指针或静默降低隔离等级。

## 交付与验证

每次完成一项可独立验收的改动，附修改路径、依据、测试结果和下一个未通过的条件。保留单一字节码 VM 与无 JIT 基线。Desktop、WASM/WASI 和 ESP32 的结果分开记录，设备端关注 320 KB RAM 约束、Flash XIP、峰值内存、每块复制量与跨界次数。性能结论需要测量。

运行受影响的合同、`just test-org-syntax org_corpus --nocapture` 和 `just status-check`。实现可用后把相应 `skip planned` 转成 `stdout` 或 `stderr`，逐例验证。决策放 ADR，稳定语义放 spec，用法放 Book，实证放 `docs/plan/`。任务状态通过 Backlog.md CLI 管理。

仅有 GitHub MCP 时，先完成源码审查并给出第一批可应用的具体补丁和测试。没有执行环境就列明待运行命令，不把静态阅读、提议示例或旧 CI 当作本轮通过。经 GitHub MCP 写入时遵循仓库的验证规则和用户授权。未经授权不合并、不发布、不打标签。若能调用子 agent，只使用 `magpie/group/cheap`，否则直接独立完成。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 按词根核对已有接口和提议，给出复用、删除或新增的源码依据，文档与调用示例一致，局部同名函数和已捕获函数值保持各自绑定。
- [ ] #2 共享视图的字节数、元素数、端序、空窗口、越界和非整宽有实跑用例，合法源写入对视图可见，独立副本不变，根租约失效后拒绝访问。
- [ ] #3 构建区覆盖重叠复制、回填不增长、容量耗尽、冻结后别名、异常退出和失败不部分写入，Book 对应例已转成可执行合同。
- [ ] #4 ZBW2 独立向量核对编码、读取、裁剪和自举固定点，覆盖非最短整数、截断、错误校验、坏目录、预算超限及容器拒绝活动资源。
- [ ] #5 短写不重复提交，写端确认与关闭分开，取消竞争只交付一次，隔离任务拒绝父闭包和活动句柄，邮箱区分 nil 消息与关闭。
- [ ] #6 外语清单预检和调用时撤权均有拒绝用例，进程调用覆盖拆帧、粘包、崩溃、迟到释放与代际复用，物理访问结束前不得复用内存。
- [ ] #7 各阶段在 docs/plan 中给出可复现的合同、Book、目标平台和性能证据，明确未验证项，保留失败记录，未满足条件不得标为完成。
<!-- AC:END -->

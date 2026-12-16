---
id: TASK-9
title: 裁决 M1.4/P2 同步回退边界并补齐剩余拒绝或合同
status: Done
assignee: []
created_date: '2026-12-15T08:35:31Z'
updated_date: '2026-12-15T15:07:32Z'
labels:
  - m1
  - io
  - decision
  - blocked
dependencies: []
references:
  - docs/plan/current.md
  - langs/core/tests/async_fs_open_contract.rs
priority: high
type: task
ordinal: 130
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
当前默认 Native 宿主纤程根循环已把 FSOpen、路径操作和文件流读写接入磁盘队列；非纤程调用、处理器转发退出、无异步后端及 flush/seek/close 仍同步。已补非纤程 open 与仅支持 open 后端的路径操作同步回退合同，仍需裁决首版是否要求全异步覆盖。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 记录 P2 裁决：首版是否要求全部文件操作异步化
- [x] #2 为剩余同步回退边界补齐拒绝或合同，并记录已开始系统调用不可抢占
- [x] #3 更新 docs/plan/current.md §4/§7.2 与相关合同测试
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
已补 4 项同步回退合同：非纤程 FSOpen、仅支持 open 后端的路径操作、处理器转发 FSOpen、处理器转发路径操作（FSListDir）；定向 async_fs_open_contract keeps_the_synchronous 4 项通过。P2 全异步范围与剩余边界决定仍待裁决。

新增无异步后端宿主合同 host_without_async_fs_keeps_the_synchronous_face：FSOpen 与路径操作直接走同步面，定向通过。

新增 handler_forwarded_stream_operations_keep_the_synchronous_fallback：处理器转发的 StreamRead/StreamWrite 走同步回退，真实读写结果正确且异步 op 提交为 0；定向通过。

2026-12-15 裁决并收口（docs/design/adrs.org ADR-117；docs/plan/current.md §4、§7.1 C6；§7.2 P2 已移除）：首版不要求全部文件操作异步。默认 Native 纤程根循环将 FSOpen（:create-new 除外）、FSStat/FSExists/FSListDir/FSMkdir/FSRemove 与 StreamRead/StreamWrite 交给有界磁盘队列；显式同步边界为非纤程调用、宿主自装根处理器、处理器转发待交付退出、无异步后端或仅支持 open 的局部后端、退出钩子/取消 unwind 清理、StreamFlush/StreamSeek/StreamClose、:create-new 临时文件获取、FSRename 提交点（始终同步，避免提交点停在挂起后）。已开始系统调用不可抢占；撤销仅对尚未交给宿主的排队请求生效，迟到结果丢弃，已发生写入不可撤回。

langs/core/tests/async_fs_open_contract.rs 新增 7 项：rename 同步提交点、:create-new 同步临时获取、flush/seek/close 同步、路径操作走队列、:atomic 临时获取与提交同步、宿主自装根处理器同步面、取消已开始写后字节保留且迟到结果丢弃。验证：RUST_MIN_STACK=134217728 cargo test --locked -p zio-core --test async_fs_open_contract → 20 通过/0 失败/0 忽略（113.14s）；-p zio-lang --test io_async_open_contract → 7 通过（48.55s）。无生产源码改动。剩余：退出钩子/取消 unwind 同步边界无专属合同（通用守卫），局部后端仅路径操作合同，OS 内核调用本身不可中断。
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
P2 已裁决并由 ADR-117 固化；同步回退边界与已开始系统调用不可抢占由合同和文档覆盖；首版不要求全异步覆盖。
<!-- SECTION:FINAL_SUMMARY:END -->

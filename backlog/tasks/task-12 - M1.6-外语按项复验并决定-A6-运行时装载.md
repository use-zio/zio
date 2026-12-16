---
id: TASK-12
title: M1.6 外语按项复验并决定 A6 运行时装载
status: Done
assignee: []
created_date: '2026-12-15T08:35:32Z'
updated_date: '2026-12-15T14:51:10Z'
labels:
  - m1
  - ffi
  - decision
  - conditional
dependencies: []
references:
  - docs/plan/current.md
  - docs/plan/feature-matrix.md
priority: medium
type: task
ordinal: 220
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
M1.6 外语能力按项声明。已有开发树 JS/Python 探针和构建期 C 桥结果，但真实包离线安装、断网运行、复合返回句柄合同和 A6 原生包装运行时装载仍需复验或 ADR 决定。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 若宣称外语能力，复验真实包离线安装与断网运行
- [x] #2 补齐复合返回句柄回传合同
- [x] #3 就 A6 运行时装载记录 ADR 决定或明确不纳入首版
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-15 完成：首版不宣称 JS/Python 出站全套（真实第三方 wheel 未复跑，环境变量 ZIO_PY_PACKAGE_FIXTURE/ZIO_PY_WHEEL_SITE 未设置）。补齐复合返回值句柄/字节回传合同：contribs/native/js/tests/handle_interop_contract.rs 新增 3 项（复合结果中的句柄直接回传另一包装、集合内嵌套句柄、跨引擎/已释放嵌套拒绝）；contribs/native/py/tests/package_mode.rs 新增复合字节信封与 i64 回传 1 项；langs/cli/tests/package_manager_contract.rs 新增 js 离线复合返回句柄 1 项。A6 原生包装运行时装载明确不纳入首版，维持 ADR-094 提议状态（docs/plan/current.md §6/§7.2 P3）。

验证（Linux x86_64 开发测试档）：cargo test --locked -p zio-js → 102 通过/0 失败（handle_interop_contract 12/12；collection_interop_contract 19/19）；RUST_MIN_STACK=134217728 cargo test --locked -p zio-py → 16 通过/1 忽略（package_mode 8 通过/1 忽略）；RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test package_manager_contract -- js_foreign py_foreign_require → 15 通过；cargo test --locked -p zio-core --test contracts -- cffi_contract:: → 14 通过。
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
复合返回值句柄/字节回传合同已由测试覆盖且实现无需改动；真实第三方包离线安装留待宣称时复验；A6 明确不入首版。
<!-- SECTION:FINAL_SUMMARY:END -->

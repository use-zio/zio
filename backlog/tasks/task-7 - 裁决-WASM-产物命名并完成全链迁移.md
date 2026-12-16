---
id: TASK-7
title: 裁决 WASM 产物命名并完成全链迁移
status: Done
assignee: []
created_date: '2026-12-15T08:35:16Z'
updated_date: '2026-12-15T09:19:12Z'
labels:
  - release
  - wasm
  - decision
  - blocked
dependencies: []
references:
  - apps/site/scripts/build-wasm.sh
  - docs/plan/release.md
  - contribs/node/zio-core/package.json
priority: high
type: task
ordinal: 70
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
当前同一浏览器引擎混用三套名字：发布组件 zio、workflow staging/notice 的 zio-wasm、实际文件与 npm 包 @lszio/zio-core 的 zio_core.*。先决定它是独立核心库产物还是语言发行物，再一次性迁移全部消费者。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 记录公开命名决定及兼容性影响：@lszio/zio-core 独立核心产物，或 zio/zio-wasm 语言发行物，并写入 release 文档
- [x] #2 同步 tools/build-wasm.sh、站点加载与构建检查、contribs/node/zio-core、release.yml、verify 脚本和测试
- [x] #3 验证 wasm 构建、站点渲染、npm 包文件与 release 资产命名一致，不只做单文件移动
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
公开浏览器 WASM 产物改为 zio.js/zio.d.ts/zio.wasm/zio.wasm.d.ts；npm 包名 @lszio/zio-core 保留并同步 main/types/files；内部 wasm-bindgen 命名空间为 ./zio_bg.js。build-wasm.sh 使用 --out-name zio，站点、npm、release.yml、justfile、verify、bundle 合同和 release 文档全部迁移；旧 zio_core.* 公开名直接移除无别名。验证：just test-wasm、bun run build、bundle_contract browser 用例、站点/npm 身份合同均通过。
<!-- SECTION:FINAL_SUMMARY:END -->

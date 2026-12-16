---
id: TASK-13
title: R4/P4：去掉 WASI 产物对 checkout 的依赖
status: Done
assignee: []
created_date: '2026-12-15T08:35:44Z'
updated_date: '2026-12-15T15:39:39Z'
labels:
  - wasi
  - decision
dependencies: []
references:
  - docs/plan/current.md
  - docs/plan/roadmap.md
priority: medium
type: task
ordinal: 230
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
zio build --target wasm-wasi 仍从 current_exe 反推仓库根并调用 cargo，不能宣称独立分发。先决定预构建 runtime 或构建期预编译方案，再移除 checkout 依赖。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 记录 R4/P4 设计决定：预构建 runtime 或构建期预编译
- [x] #2 安装树在没有源码 checkout 时可以生成 WASI 制品
- [x] #3 验证独立分发与目标平台运行合同，未完成前保持未宣称
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-15 完成（ADR-118；docs/plan/current.md §7.1 C7／§8 R4；platforms/roadmap/feature-matrix 同步）：核心发行树携带预构建 share/zio/wasi/zio-wasi-template.wasm；`zio build --target wasm-wasi` 从安装树 share/zio/wasi 或 ZIO_PATH 定位模板，将 payload 作为 active data segment 注入并写 24 字节 slot（ZIOPAYLD + offset + length + FNV-1a checksum），输出单个自包含 .wasm；仅在开发 checkout 缺模板时回退 cargo。payload 位于模板原始初始内存 __heap_end 之上独立页；运行时验证 heap/payload 区域并在解码前后校验 checksum，违例退出 2。tools/package.sh core 装配模板，.github/workflows/ci.yml rust job 安装 wasm32-wasip1（release workflow 已含）。

验证（Linux x86_64）：cargo build --locked --release -p zio-wasi --target wasm32-wasip1 成功；RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test bundle_contract → 20 通过/0 失败/0 忽略（含 installed_wasi_build_needs_no_checkout_or_cargo 与 wasi_payload_survives_heap_allocations；wasmtime 缺失的运行时项按文档跳过路径，本机 Node v26 node:wasi 实跑 examples/toolchain/app.zio 输出 49/50，大 payload 输出 20000\\n42）；tools/package.sh core --profile release 装配模板并列入 manifest；rustfmt 三文件 clean，clippy zio-lang clean。WASI 仍未宣称：本机无 wasmtime，权限/发行归档/异机运行未复验。
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
R4/P4 构建路径关闭：安装树无 checkout/cargo 可产出单文件 WASI 制品，模板/区域/校验和合同通过；WASI 运行时与异机发行证据仍按项保留未宣称。
<!-- SECTION:FINAL_SUMMARY:END -->

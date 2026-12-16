---
id: TASK-11
title: M1.5 网络按项复验（TCP/DNS/TLS/HTTP、取消与 Happy Eyeballs）
status: Done
assignee: []
created_date: '2026-12-15T08:35:32Z'
updated_date: '2026-12-15T14:51:10Z'
labels:
  - m1
  - network
  - conditional
dependencies: []
references:
  - docs/plan/current.md
  - docs/plan/roadmap.md
priority: medium
type: task
ordinal: 210
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
M1.5 网络是宣称时才验证的按项能力；历史记录有 TCP/TLS/HTTP 合同与实现，但本轮未复验，且 Happy Eyeballs 等仍缺。若不宣称则明确保持未宣称，不阻断首发。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 明确决定是否宣称网络能力及目标平台
- [x] #2 若宣称，按目标复验 TCP/DNS/TLS/HTTP、并发与取消、慢客户端和 Happy Eyeballs
- [x] #3 若不复验，在 current.md/feature-matrix 明确标为未复验而非通过
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-15 裁决：首版不宣称 M1.5 网络能力（不阻断首发）；仅在 Linux x86_64 开发树定向复跑现有合同，不替代宣称门。缺口：无 Happy Eyeballs（connect_named 按候选串行拨号共享同一绝对期限，首个不可达候选可耗尽期限）、tcp-listen 仅数字 IP、无并发 TLS 服务合同、abandoned accept/connect 迟到结果与 DNS 解析失败无直接合同。

定向复跑（子代理，Linux x86_64）：RUST_MIN_STACK=134217728 cargo test --locked -p zio-host --test tcp_contract --test tcp_dns_contract --test tls_contract --test http_io_contract → 14+8+7+9=38 通过；-p zio-host --lib transport::tcp:: → 1 通过；-p zio-lang --test io_tcp_contract --test io_tls_contract --test http_contract → 4+3+10=17 通过；examples/acceptance/service/main.zio 以 app 模式与授权端点实跑退出 0（echo-status 201、慢客户端隔离、TLS 200、取消与 close 一次/复用拒绝）。docs/plan/current.md §3/§4/§7/§9.1 与 feature-matrix 已标注本轮定向复跑但不宣称；修正 libs/zio/http.zio 过时 TLS 注释。
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
首版不宣称网络；现有合同定向复跑通过但 Happy Eyeballs 等缺口保留，宣称时再按目标补齐并复验。
<!-- SECTION:FINAL_SUMMARY:END -->

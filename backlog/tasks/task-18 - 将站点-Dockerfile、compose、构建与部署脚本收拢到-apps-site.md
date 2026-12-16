---
id: TASK-18
title: 将站点 Dockerfile、compose、构建与部署脚本收拢到 apps/site
status: Done
assignee: []
created_date: '2026-12-15T09:18:40Z'
updated_date: '2026-12-15T09:18:49Z'
labels:
  - site
  - layout
dependencies: []
references:
  - apps/site/Dockerfile
  - apps/site/docker-compose.dokploy.yml
  - docs/plan/deployment.md
priority: medium
type: task
ordinal: 320
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
落地页相关容器与脚本统一归 apps/site 所有，根目录和 tools 只保留跨仓库基础设施。
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Dockerfile、docker-compose.dokploy.yml、docker-compose.local.yml 位于 apps/site
- [x] #2 build-wasm.sh、build-site-zioge.sh、deploy-stack.sh、preview-stack.sh 位于 apps/site/scripts
- [x] #3 workflows、justfile、docs、server README 和站点构建脚本引用全部更新并通过验证
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
已将 Dockerfile、两份 compose 及 build-wasm/build-site-zioge/deploy-stack/preview-stack 脚本移至 apps/site；workflows、justfile、站点脚本、docs 与 server README 引用同步；compose config、bash -n、站点构建、身份合同与打包脚本实跑通过。
<!-- SECTION:FINAL_SUMMARY:END -->

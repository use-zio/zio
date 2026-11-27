# 站点部署与验收

[部署 Compose](../../docker-compose.dokploy.yml)定义 `site` 服务并暴露栈内端口 80。镜像由 [Dockerfile.zio-site](../../Dockerfile.zio-site)构建，使用 Zio CLI 启动应用型 `.zioge`。SSR 路由和本地自检见[服务说明](../../apps/server/README.md)。

## 本地与生产入口

用[本地 Compose 覆盖](../../docker-compose.local.yml)把服务绑定到 `127.0.0.1:18080`，从仓库根启动。

```sh
docker compose -f docker-compose.dokploy.yml -f docker-compose.local.yml up --build
```

生产部署使用 `main` 与 `site:80`。手动部署入口见[部署工作流](../../.github/workflows/deploy.yml)，PR 预览见[预览工作流](../../.github/workflows/preview.yml)。回滚使用上一次验证的镜像或提交。平台中的实际栈状态需从部署记录核实。

## 验收

检查首页、语法、参考、星图、Live 实验与 `/data/concepts-graph.json`。在浏览器执行示例并核对页脚版本、commit 与部署修订。改动 `langs/` 源码时按仓库约定重建 WASM，再构建镜像。构建与本地检查的结果分别记录，线上验证以实际入口为准。

[容器切换验收](history/2026-11-22-s2-container-compose-acceptance.md)记录首次镜像和 Compose 验证。[静态站部署旧规程](history/deployment-static-site.md)保留原运维记录。
